//! The recovery journal, and the Windows publication path that writes it.
//!
//! A publication records what it is about to do in a sidecar slot before it
//! touches the target, and retires that slot only once the new content is
//! verified — so an interrupted write is always explained by a record naming
//! the predecessor and successor digests. The record format and slot
//! selection are shared; the calls that publish and roll back are Windows'.

use super::*;

pub(super) fn read_windows_recovery_record(path: &Path) -> io::Result<Option<RecoveryRecord>> {
    let mut file = match past_other_readers(|| File::open(path)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let file_len = file.metadata()?.len();
    if file_len < RECOVERY_HEADER_LEN as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("recovery bundle '{}' is truncated", path.display()),
        ));
    }
    let mut header = [0_u8; RECOVERY_HEADER_LEN];
    file.read_exact(&mut header)?;
    let allowed_flags = RECOVERY_FLAG_BEFORE_PRESENT | RECOVERY_FLAG_READ_ONLY;
    if header[..16] != RECOVERY_HEADER_MAGIC
        || header[89..96].iter().any(|byte| *byte != 0)
        || header[88] & !allowed_flags != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("recovery bundle '{}' has an invalid header", path.display()),
        ));
    }
    let expected_header_checksum: [u8; 32] = Sha256::new()
        .chain_update(b"rspice-windows-recovery-header\0v1\0")
        .chain_update(&header[..RECOVERY_HEADER_PREFIX_LEN])
        .finalize()
        .into();
    let mut header_checksum = [0_u8; 32];
    header_checksum.copy_from_slice(&header[RECOVERY_HEADER_PREFIX_LEN..RECOVERY_HEADER_LEN]);
    if header_checksum != expected_header_checksum {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "recovery bundle '{}' failed header verification",
                path.display()
            ),
        ));
    }

    let mut generation = [0_u8; 8];
    generation.copy_from_slice(&header[16..24]);
    let generation = u64::from_le_bytes(generation);
    if generation == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("recovery bundle '{}' has generation zero", path.display()),
        ));
    }
    let mut transaction = [0_u8; 16];
    transaction.copy_from_slice(&header[24..40]);
    let mut backup_id = [0_u8; 16];
    backup_id.copy_from_slice(&header[40..56]);
    let mut target_binding = [0_u8; 32];
    target_binding.copy_from_slice(&header[56..88]);
    let before_present = header[88] & RECOVERY_FLAG_BEFORE_PRESENT != 0;
    let mut predecessor_len = [0_u8; 8];
    predecessor_len.copy_from_slice(&header[96..104]);
    let predecessor_len = u64::from_le_bytes(predecessor_len);
    let mut successor_len = [0_u8; 8];
    successor_len.copy_from_slice(&header[104..112]);
    let successor_len = u64::from_le_bytes(successor_len);
    let mut predecessor_digest = [0_u8; 32];
    predecessor_digest.copy_from_slice(&header[112..144]);
    let mut successor_digest = [0_u8; 32];
    successor_digest.copy_from_slice(&header[144..176]);
    let empty_digest: [u8; 32] = Sha256::digest([]).into();
    if !before_present && (predecessor_len != 0 || predecessor_digest != empty_digest) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "recovery bundle '{}' has bytes for an absent predecessor",
                path.display()
            ),
        ));
    }
    let payload_end = (RECOVERY_HEADER_LEN as u64)
        .checked_add(predecessor_len)
        .and_then(|len| len.checked_add(successor_len))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "recovery size overflow"))?;
    if file_len < payload_end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("recovery bundle '{}' has a truncated image", path.display()),
        ));
    }
    if hash_exact_section(&mut file, predecessor_len)? != predecessor_digest
        || hash_exact_section(&mut file, successor_len)? != successor_digest
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "recovery bundle '{}' failed image verification",
                path.display()
            ),
        ));
    }

    let trailing = file_len - payload_end;
    if trailing > RECOVERY_RESOLUTION_LEN as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "recovery bundle '{}' has unexpected trailing data",
                path.display()
            ),
        ));
    }
    let transaction = Uuid::from_bytes(transaction);
    let state = if trailing == RECOVERY_RESOLUTION_LEN as u64 {
        let mut trailer = [0_u8; RECOVERY_RESOLUTION_LEN];
        file.read_exact(&mut trailer)?;
        decode_recovery_resolution(&trailer, generation, transaction, header_checksum)
            .map(RecoveryRecordState::Resolved)
            .unwrap_or(RecoveryRecordState::Prepared)
    } else {
        // A torn append can only lose resolution, never either retained image.
        // Treat it as Prepared and infer the outcome from exact target bytes.
        RecoveryRecordState::Prepared
    };
    Ok(Some(RecoveryRecord {
        generation,
        transaction,
        backup_id: Uuid::from_bytes(backup_id),
        target_binding,
        before_present,
        predecessor_len,
        successor_len,
        predecessor_digest,
        successor_digest,
        predecessor_read_only: header[88] & RECOVERY_FLAG_READ_ONLY != 0,
        header_checksum,
        state,
    }))
}

pub(super) fn seal_file_image(
    source_path: &Path,
    destination: &mut File,
    expected_len: u64,
    expected_digest: [u8; 32],
) -> io::Result<()> {
    let mut source = past_other_readers(|| File::open(source_path))?;
    let mut total = 0_u64;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "recovery image size overflow")
        })?;
        hasher.update(&buffer[..read]);
        destination.write_all(&buffer[..read])?;
    }
    let actual_digest: [u8; 32] = hasher.finalize().into();
    if total != expected_len || actual_digest != expected_digest {
        return Err(io::Error::other(format!(
            "'{}' changed while its recovery image was being sealed",
            source_path.display()
        )));
    }
    Ok(())
}

/// Bind a record to the destination it explains. The pathname is taken as the
/// caller states it, so a record is owned by exactly the destination whose
/// resolution produced it.
pub(super) fn target_binding_digest(path: &Path) -> [u8; 32] {
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        hasher.update(b"rspice-unix-recovery-target\0v1\0");
        hasher.update(path.as_os_str().as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        hasher.update(b"rspice-windows-recovery-target\0v1\0");
        for unit in path.as_os_str().encode_wide() {
            hasher.update(unit.to_le_bytes());
        }
    }
    hasher.finalize().into()
}

/// Every binding under which durable evidence still names this destination.
///
/// A record is always sealed under the first: the destination's resolved
/// identity. Evidence sealed before that identity was resolved names this same
/// file by the pathname a lexical derivation produced, and that digest is
/// honoured on read — it is a digest of this very destination, so it can admit
/// no other file's record, while refusing it would strand a crashed
/// publication behind a pathname nothing can ever reconcile.
fn accepted_target_bindings(target: &Path) -> Vec<[u8; 32]> {
    let mut bindings = vec![target_binding_digest(target)];
    if let Some(lexical) = pre_resolution_destination(target) {
        let binding = target_binding_digest(&lexical);
        if !bindings.contains(&binding) {
            bindings.push(binding);
        }
    }
    bindings
}

pub(super) fn select_active_windows_recovery(
    target: &Path,
) -> Result<Option<ActiveRecoveryRecord>, PublicationFailure> {
    recovery_records(target).map(|mut records| records.pop())
}

/// The publications of `target` its journal holds, the newest last.
fn recovery_records(target: &Path) -> Result<Vec<ActiveRecoveryRecord>, PublicationFailure> {
    let bindings = accepted_target_bindings(target);
    let slots = recovery_slot_paths(target);
    let mut valid = Vec::new();
    let mut invalid = Vec::new();

    for (slot_index, path) in slots.iter().enumerate() {
        match read_windows_recovery_record(path) {
            Ok(Some(record)) if bindings.contains(&record.target_binding) => {
                valid.push(ActiveRecoveryRecord {
                    slot_index,
                    path: path.clone(),
                    record,
                });
            }
            Ok(Some(_)) => invalid.push((
                path.clone(),
                "target binding does not match the canonical pathname".to_owned(),
            )),
            Ok(None) => {}
            Err(error) => invalid.push((path.clone(), error.to_string())),
        }
    }

    if !invalid.is_empty() {
        return Err(PublicationFailure::Uncertain {
            message: format!(
                "foreign or corrupted recovery evidence exists for '{}': {invalid:?}",
                target.display()
            ),
            recovery_paths: invalid.into_iter().map(|(path, _)| path).collect(),
        });
    }

    if let [left, right] = valid.as_slice()
        && left.record.generation == right.record.generation
        && left.record != right.record
    {
        return Err(PublicationFailure::Uncertain {
            message: format!(
                "recovery slots for '{}' contain ambiguous generation {} transactions",
                target.display(),
                left.record.generation
            ),
            recovery_paths: valid.into_iter().map(|slot| slot.path).collect(),
        });
    }
    valid.sort_by_key(|slot| slot.record.generation);
    Ok(valid)
}

#[cfg(windows)]
pub(super) fn install_windows_recovery_bundle(
    target: &Path,
    staged: &Path,
    predecessor_digest: [u8; 32],
    successor_digest: [u8; 32],
) -> Result<ActiveRecoveryRecord, PublicationFailure> {
    install_recovery_bundle(
        target,
        staged,
        Some(predecessor_digest),
        successor_digest,
        Uuid::new_v4(),
    )
}

pub(super) fn install_recovery_bundle(
    target: &Path,
    staged: &Path,
    predecessor_digest: Option<[u8; 32]>,
    successor_digest: [u8; 32],
    backup_id: Uuid,
) -> Result<ActiveRecoveryRecord, PublicationFailure> {
    let active = select_active_windows_recovery(target)?;
    let generation =
        active
            .as_ref()
            .map_or(Ok(1), |active| {
                active.record.generation.checked_add(1).ok_or_else(|| {
                    io::Error::other("native recovery generation counter is exhausted")
                })
            })
            .map_err(PublicationFailure::Safe)?;
    let slot_index = active.as_ref().map_or(0, |active| 1 - active.slot_index);
    let path = recovery_slot_paths(target)[slot_index].clone();
    let transaction = Uuid::new_v4();
    let target_binding = target_binding_digest(target);
    let successor_metadata = std::fs::metadata(staged).map_err(PublicationFailure::Safe)?;
    let predecessor_metadata = match predecessor_digest {
        Some(_) => Some(std::fs::metadata(target).map_err(PublicationFailure::Safe)?),
        None => {
            if !matches!(target.try_exists(), Ok(false)) {
                return Err(PublicationFailure::Safe(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "recovery expected missing destination '{}'",
                        target.display()
                    ),
                )));
            }
            None
        }
    };
    let predecessor_len = predecessor_metadata
        .as_ref()
        .map_or(0, std::fs::Metadata::len);
    let successor_len = successor_metadata.len();
    let predecessor_read_only = predecessor_metadata
        .as_ref()
        .is_some_and(|metadata| metadata.permissions().readonly());
    let predecessor_digest = predecessor_digest.unwrap_or_else(|| Sha256::digest([]).into());
    let before_present = predecessor_metadata.is_some();
    let header = encode_recovery_header(RecoveryHeaderInput {
        generation,
        transaction,
        backup_id,
        target_binding,
        before_present,
        predecessor_len,
        successor_len,
        predecessor_digest,
        successor_digest,
        predecessor_read_only,
    });
    let mut header_checksum = [0_u8; 32];
    header_checksum.copy_from_slice(&header[RECOVERY_HEADER_PREFIX_LEN..]);
    let expected = RecoveryRecord {
        generation,
        transaction,
        backup_id,
        target_binding,
        before_present,
        predecessor_len,
        successor_len,
        predecessor_digest,
        successor_digest,
        predecessor_read_only,
        header_checksum,
        state: RecoveryRecordState::Prepared,
    };

    let (temporary, mut file) = create_unique_sibling(&path).map_err(PublicationFailure::Safe)?;
    let sealed = (|| -> io::Result<()> {
        file.write_all(&header)?;
        if before_present {
            seal_file_image(target, &mut file, predecessor_len, predecessor_digest)?;
        }
        seal_file_image(staged, &mut file, successor_len, successor_digest)?;
        file.flush()?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = sealed {
        remove_unpublished_temp(&temporary);
        return Err(PublicationFailure::Safe(error));
    }
    match read_windows_recovery_record(&temporary) {
        Ok(Some(record)) if record == expected => {}
        observation => {
            remove_unpublished_temp(&temporary);
            return Err(PublicationFailure::Safe(io::Error::other(format!(
                "new recovery bundle failed reopen verification: {observation:?}"
            ))));
        }
    }

    // A recovery slot is an ownership record, never an overwrite target. If a
    // foreign or raced pathname exists, preserve both files and fail closed.
    let raw_result = move_no_replace_raw(&temporary, &path);
    let installed = read_windows_recovery_record(&path);
    if matches!(installed, Ok(Some(ref record)) if record == &expected) {
        sync_parent_of(&path).map_err(|error| PublicationFailure::Uncertain {
            message: format!(
                "recovery generation {generation} was installed but its directory entry could not be synchronized: {error}"
            ),
            recovery_paths: vec![path.clone()],
        })?;
        return Ok(ActiveRecoveryRecord {
            slot_index,
            path,
            record: expected,
        });
    }
    if matches!(read_windows_recovery_record(&temporary), Ok(Some(ref record)) if record == &expected)
    {
        remove_unpublished_temp(&temporary);
        return Err(PublicationFailure::Safe(raw_result.err().unwrap_or_else(
            || {
                io::Error::other(
                    "recovery-slot move reported success without installing the bundle",
                )
            },
        )));
    }
    let raw_message = raw_result
        .map(|()| "the platform call reported success".to_owned())
        .unwrap_or_else(|error| error.to_string());
    Err(PublicationFailure::Uncertain {
        message: format!(
            "recovery generation {generation} installation has an unverified postcondition ({raw_message}); installed observation: {installed:?}"
        ),
        recovery_paths: recovery_paths(&[&temporary, &path]),
    })
}

pub(super) fn append_windows_recovery_resolution(
    active: &ActiveRecoveryRecord,
    resolution: PublicationResolution,
) -> Result<(), PublicationFailure> {
    let observed = read_windows_recovery_record(&active.path).map_err(|error| {
        PublicationFailure::Uncertain {
            message: format!("active recovery bundle could not be reopened: {error}"),
            recovery_paths: vec![active.path.clone()],
        }
    })?;
    let Some(mut observed) = observed else {
        return Err(PublicationFailure::Uncertain {
            message: "active recovery bundle disappeared before resolution".to_owned(),
            recovery_paths: vec![active.path.clone()],
        });
    };
    let observed_state = observed.state;
    observed.state = RecoveryRecordState::Prepared;
    let mut expected_identity = active.record.clone();
    expected_identity.state = RecoveryRecordState::Prepared;
    if observed != expected_identity {
        return Err(PublicationFailure::Uncertain {
            message: "active recovery generation changed before resolution".to_owned(),
            recovery_paths: vec![active.path.clone()],
        });
    }
    match observed_state {
        RecoveryRecordState::Resolved(existing) if existing == resolution => return Ok(()),
        RecoveryRecordState::Resolved(existing) => {
            return Err(PublicationFailure::Uncertain {
                message: format!(
                    "recovery transaction is already resolved as {existing:?}, not {resolution:?}"
                ),
                recovery_paths: vec![active.path.clone()],
            });
        }
        RecoveryRecordState::Prepared => {}
    }
    let payload_end = (RECOVERY_HEADER_LEN as u64)
        .checked_add(active.record.predecessor_len)
        .and_then(|len| len.checked_add(active.record.successor_len))
        .ok_or_else(|| PublicationFailure::Uncertain {
            message: "recovery bundle payload size overflow".to_owned(),
            recovery_paths: vec![active.path.clone()],
        })?;
    let trailer = encode_recovery_resolution(&active.record, resolution);
    let write_result = (|| -> io::Result<()> {
        let mut file =
            past_other_readers(|| OpenOptions::new().read(true).write(true).open(&active.path))?;
        file.set_len(payload_end)?;
        file.seek(std::io::SeekFrom::Start(payload_end))?;
        file.write_all(&trailer)?;
        file.flush()?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        return Err(PublicationFailure::Uncertain {
            message: format!("recovery resolution could not be synchronized: {error}"),
            recovery_paths: vec![active.path.clone()],
        });
    }
    let mut expected_resolved = active.record.clone();
    expected_resolved.state = RecoveryRecordState::Resolved(resolution);
    match read_windows_recovery_record(&active.path) {
        Ok(Some(record)) if record == expected_resolved => Ok(()),
        observation => Err(PublicationFailure::Uncertain {
            message: format!(
                "recovery resolution did not survive reopen verification: {observation:?}"
            ),
            recovery_paths: vec![active.path.clone()],
        }),
    }
}

#[cfg(windows)]
pub(super) fn recovery_blocked(
    target: &Path,
    active: &ActiveRecoveryRecord,
    message: impl Into<String>,
) -> PublicationFailure {
    let slots = recovery_slot_paths(target);
    let backup = recovery_backup_path(target, active.record.backup_id);
    let rollback = recovery_rollback_path(target, active.record.backup_id);
    PublicationFailure::Uncertain {
        message: message.into(),
        recovery_paths: recovery_paths(&[target, &slots[0], &slots[1], &backup, &rollback]),
    }
}

#[cfg(windows)]
pub(super) fn resolve_windows_recovery_slot(
    target: &Path,
    successor_digest: [u8; 32],
    resolution: PublicationResolution,
) -> Result<(), PublicationFailure> {
    let active =
        select_active_windows_recovery(target)?.ok_or_else(|| PublicationFailure::Uncertain {
            message: "publication has no durable recovery generation".to_owned(),
            recovery_paths: vec![target.to_path_buf()],
        })?;
    if active.record.successor_digest != successor_digest {
        return Err(recovery_blocked(
            target,
            &active,
            "active recovery generation does not describe the staged successor",
        ));
    }
    append_windows_recovery_resolution(&active, resolution)
}

#[cfg(unix)]
pub(super) fn remove_verified_recovery_sidecar(
    path: &Path,
    expected_role: ObservedFileRole,
    predecessor_digest: [u8; 32],
    successor_digest: [u8; 32],
) -> io::Result<()> {
    let role = observe_file_role(path, predecessor_digest, successor_digest);
    if matches!(role, ObservedFileRole::Missing) {
        return Ok(());
    }
    if role != expected_role && !matches!(role, ObservedFileRole::Both) {
        return Err(io::Error::other(format!(
            "recovery sidecar '{}' changed before cleanup ({role:?})",
            path.display()
        )));
    }
    std::fs::remove_file(path)?;
    sync_parent_of(path)
}

/// Settle what an interrupted publication of `target` left, by the exact
/// bytes in place: `target` keeps, or gets back, one whole version of the
/// file, and what lies beside it goes.
#[cfg(windows)]
pub(super) fn reconcile_windows_recovery_slots(target: &Path) -> Result<(), PublicationFailure> {
    let Some(active) = select_active_windows_recovery(target)? else {
        return Ok(());
    };
    if matches!(active.record.state, RecoveryRecordState::Prepared) {
        let observed = current_digest(target).map_err(PublicationFailure::Safe)?;
        match file_role(
            &Ok(observed),
            active.record.predecessor_digest,
            active.record.successor_digest,
        ) {
            // The new version is in place, whole: it was published, and only
            // the marker that says so is missing.
            ObservedFileRole::Replacement | ObservedFileRole::Both => {}
            // The version it was to replace was never moved, or was put back.
            ObservedFileRole::Replaced => {}
            ObservedFileRole::Missing => restore_file_moved_aside(target, &active)?,
            ObservedFileRole::Other | ObservedFileRole::Unreadable => {
                return set_recovery_aside(target, &active);
            }
        }
    }
    // A publication marked as ended says nothing of what was written to the
    // file since: that is what the file holds now.
    if let Err(error) = clean_up_windows_recovery(target) {
        log::warn!(
            "what an earlier save of '{}' left beside it stays until the next one: {error}",
            target.display()
        );
    }
    Ok(())
}

/// Put back the file a publication moved aside before it was interrupted.
/// Nothing but that publication gives a file its backup name, so what is
/// there is what stood at `target`. With nothing there, somebody has taken
/// the file away since, and it stays away.
#[cfg(windows)]
fn restore_file_moved_aside(
    target: &Path,
    active: &ActiveRecoveryRecord,
) -> Result<(), PublicationFailure> {
    let backup = recovery_backup_path(target, active.record.backup_id);
    match move_no_replace_raw(&backup, target) {
        Ok(()) => {
            log::warn!(
                "'{}' is back as it was before a save of it was interrupted",
                target.display()
            );
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(PublicationFailure::Safe(error)),
    }
}

/// Remove the evidence of the settled publications of `target`, the oldest
/// first, so no record is left to be read as the newest. A record stays while
/// a file it names cannot be removed, for the next publication to try again.
#[cfg(windows)]
pub(super) fn clean_up_windows_recovery(target: &Path) -> Result<(), PublicationFailure> {
    for ActiveRecoveryRecord { path, record, .. } in recovery_records(target)? {
        remove_recovery_sidecars(target, &record)
            .and_then(|()| remove_transaction_temp(&path))
            .map_err(PublicationFailure::Safe)?;
    }
    Ok(())
}

/// Remove the files the publication `record` describes moved aside. The
/// record holds what each of them holds; one that holds anything else is what
/// another program wrote at the last instant, and stays.
fn remove_recovery_sidecars(target: &Path, record: &RecoveryRecord) -> io::Result<()> {
    for sidecar in [
        recovery_backup_path(target, record.backup_id),
        recovery_rollback_path(target, record.backup_id),
    ] {
        match current_digest(&sidecar)? {
            None => {}
            Some(digest)
                if digest == record.predecessor_digest || digest == record.successor_digest =>
            {
                remove_transaction_temp(&sidecar)?;
            }
            Some(_) => log::warn!(
                "'{}' holds a version of '{}' another program wrote while it was being saved, and is kept",
                sidecar.display(),
                target.display()
            ),
        }
    }
    Ok(())
}

/// Another program wrote `target` after a publication of it was interrupted.
/// The file stays as that program left it, and the journal, which holds both
/// versions of the interrupted publication, is kept under a name no
/// publication reads.
pub(super) fn set_recovery_aside(
    target: &Path,
    active: &ActiveRecoveryRecord,
) -> Result<(), PublicationFailure> {
    let aside = path_with_suffix(
        target,
        &format!("{RECOVERY_INTERRUPTED_SUFFIX}{}", active.record.transaction),
    );
    remove_recovery_sidecars(target, &active.record)
        .and_then(|()| move_no_replace_raw(&active.path, &aside))
        .and_then(|()| sync_parent_of(target))
        .map_err(PublicationFailure::Safe)?;
    log::warn!(
        "'{}' changed after a save of it was interrupted and stays as it is; both versions of \
         that save are kept in '{}'",
        target.display(),
        aside.display()
    );
    Ok(())
}

#[cfg(windows)]
pub(super) fn publish_retaining_predecessor(
    staged: &Path,
    target: &Path,
    predecessor: Option<[u8; 32]>,
    staged_digest: [u8; 32],
) -> Result<Option<Displaced>, PublicationFailure> {
    let Some(predecessor_digest) = predecessor else {
        move_no_replace_checked(staged, target, staged_digest)?;
        return Ok(None);
    };

    let recovery =
        install_windows_recovery_bundle(target, staged, predecessor_digest, staged_digest)?;
    let displaced = recovery_backup_path(target, recovery.record.backup_id);
    match replace_file_checked(
        target,
        staged,
        &displaced,
        predecessor_digest,
        staged_digest,
    ) {
        Ok(digest) => Ok(Some(Displaced {
            path: displaced,
            digest,
        })),
        Err(PublicationFailure::Safe(error)) => {
            resolve_publication_recovery(
                target,
                Some(&displaced),
                staged_digest,
                PublicationResolution::Aborted,
            )?;
            Err(PublicationFailure::Safe(error))
        }
        Err(PublicationFailure::Uncertain {
            message,
            recovery_paths: paths,
        }) => Err(PublicationFailure::Uncertain {
            message,
            recovery_paths: merge_recovery_paths(paths, [recovery.path, displaced]),
        }),
    }
}

#[cfg(windows)]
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
    let active =
        select_active_windows_recovery(target)?.ok_or_else(|| PublicationFailure::Uncertain {
            message: "rollback has no active recovery generation".to_owned(),
            recovery_paths: vec![target.to_path_buf(), predecessor.to_path_buf()],
        })?;
    let recorded_predecessor = recovery_backup_path(target, active.record.backup_id);
    if predecessor != recorded_predecessor {
        return Err(recovery_blocked(
            target,
            &active,
            format!(
                "rollback predecessor '{}' is not the active transaction backup '{}'",
                predecessor.display(),
                recorded_predecessor.display()
            ),
        ));
    }
    let successor = recovery_rollback_path(target, active.record.backup_id);
    if !matches!(successor.try_exists(), Ok(false)) {
        return Err(recovery_blocked(
            target,
            &active,
            "rollback successor path already exists",
        ));
    }
    replace_file_checked(
        target,
        predecessor,
        &successor,
        successor_digest,
        predecessor_digest,
    )?;
    Ok(successor)
}

#[cfg(windows)]
pub(super) fn replace_file_checked(
    replaced: &Path,
    replacement: &Path,
    backup: &Path,
    replaced_digest: [u8; 32],
    replacement_digest: [u8; 32],
) -> Result<[u8; 32], PublicationFailure> {
    use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_ACL_ERRORS, ReplaceFileW};

    // ReplaceFileW asks for WRITE_DAC on the destination while merging its
    // access list, which a folder may withhold from a user who may otherwise
    // replace files in it. The staged sibling already carries the access list
    // (`stage_windows_file_access`), so only that redundant step is ignored.
    let replaced_w = wide(replaced);
    let replacement_w = wide(replacement);
    let backup_w = wide(backup);
    // REPLACEFILE_WRITE_THROUGH is explicitly unsupported. Durability is
    // established by synchronizing both staged bytes and the parent metadata
    // boundary around this call instead of relying on that inert flag.
    //
    // Another program that has either file open makes the call fail with both
    // still in place, so it can be made again.
    let result = past_other_readers(|| {
        let replaced = unsafe {
            ReplaceFileW(
                replaced_w.as_ptr(),
                replacement_w.as_ptr(),
                backup_w.as_ptr(),
                REPLACEFILE_IGNORE_ACL_ERRORS,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if replaced == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    });
    let moved_aside = current_digest(backup);
    let observation = ReplaceObservation {
        replaced: observe_file_role(replaced, replaced_digest, replacement_digest),
        replacement: observe_file_role(replacement, replaced_digest, replacement_digest),
        backup: file_role(&moved_aside, replaced_digest, replacement_digest),
    };
    // The file moved aside is whatever was in place at that instant; the
    // caller compares it with what it expected there.
    if result.is_ok()
        && observation.replaced.is_replacement()
        && matches!(observation.replacement, ObservedFileRole::Missing)
        && let Ok(Some(moved_aside)) = moved_aside
    {
        return Ok(moved_aside);
    }
    let call_error = result.err().unwrap_or_else(|| {
        io::Error::other(format!(
            "ReplaceFileW reported success without its verified postcondition for '{}'",
            replaced.display()
        ))
    });

    match replacement_failure_recovery(observation) {
        ReplaceFailureRecovery::InputIntact => Err(PublicationFailure::Safe(call_error)),
        ReplaceFailureRecovery::RestoreBackupIntoReplaced => {
            move_no_replace_checked(backup, replaced, replaced_digest).map_err(|failure| {
                recovery_step_failure(
                    "ReplaceFileW left the replaced path missing and its backup could not be restored",
                    failure,
                    &[replaced, replacement, backup],
                )
            })?;
            let restored = observe_replace(
                replaced,
                replacement,
                backup,
                replaced_digest,
                replacement_digest,
            );
            if restored.input_is_intact() {
                Err(PublicationFailure::Safe(call_error))
            } else {
                Err(PublicationFailure::Uncertain {
                    message: format!(
                        "ReplaceFileW backup restoration produced an unexpected state: {restored:?}"
                    ),
                    recovery_paths: recovery_paths(&[replaced, replacement, backup]),
                })
            }
        }
        ReplaceFailureRecovery::RestoreCompletedReplacement => {
            move_no_replace_checked(replaced, replacement, replacement_digest).map_err(
                |failure| {
                    recovery_step_failure(
                        "ReplaceFileW failed after completing replacement and the successor could not be returned to staging",
                        failure,
                        &[replaced, replacement, backup],
                    )
                },
            )?;
            move_no_replace_checked(backup, replaced, replaced_digest).map_err(|failure| {
                recovery_step_failure(
                    "ReplaceFileW completed despite reporting failure and its predecessor backup could not be restored",
                    failure,
                    &[replaced, replacement, backup],
                )
            })?;
            let restored = observe_replace(
                replaced,
                replacement,
                backup,
                replaced_digest,
                replacement_digest,
            );
            if restored.input_is_intact() {
                Err(PublicationFailure::Safe(call_error))
            } else {
                Err(PublicationFailure::Uncertain {
                    message: format!(
                        "ReplaceFileW completed despite reporting failure and rollback produced an unexpected state: {restored:?}"
                    ),
                    recovery_paths: recovery_paths(&[replaced, replacement, backup]),
                })
            }
        }
        ReplaceFailureRecovery::Uncertain => Err(PublicationFailure::Uncertain {
            message: format!(
                "ReplaceFileW for '{}' returned an unverified state after {call_error}: {observation:?}",
                replaced.display()
            ),
            recovery_paths: recovery_paths(&[replaced, replacement, backup]),
        }),
    }
}

#[cfg(windows)]
pub(super) fn read_windows_file_security(path: &Path) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    };

    const OBSERVED_CONTRACT: u32 =
        OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

    use windows_sys::Win32::Security::GetFileSecurityW;

    let path = wide(path);
    let mut needed = 0_u32;
    unsafe {
        GetFileSecurityW(
            path.as_ptr(),
            OBSERVED_CONTRACT,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut descriptor = vec![0_u8; needed as usize];
    let read = unsafe {
        GetFileSecurityW(
            path.as_ptr(),
            OBSERVED_CONTRACT,
            descriptor.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    descriptor.truncate(needed as usize);
    Ok(descriptor)
}

/// Give the staged `successor` the access list of the `predecessor` it
/// replaces, so replacing a file does not change who may read or write it.
///
/// A folder may let a user create, change and delete files and still withhold
/// the right to change their access list, as a share opened for changes does.
/// The successor then keeps the rights the folder hands down, as a file saved
/// there by any other program does.
#[cfg(windows)]
pub(super) fn stage_windows_file_access(predecessor: &Path, successor: &Path) {
    if let Err(error) = copy_windows_file_security(predecessor, successor) {
        log::warn!(
            "'{}' is saved with the access its folder gives new files; the access list of the \
             file it replaces could not be copied: {error}",
            predecessor.display()
        );
    }
}

/// Copy the access list of `source` onto `destination`, and its group and
/// owner where Windows lets this user name them: an ordinary user of a folder
/// may not, and neither says who may read or write the file.
#[cfg(windows)]
fn copy_windows_file_security(source: &Path, destination: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        SetFileSecurityW,
    };

    let mut descriptor = read_windows_file_security(source)?;
    let destination_wide = wide(destination);
    let mut set = |part: u32| {
        let written = unsafe {
            SetFileSecurityW(
                destination_wide.as_ptr(),
                part,
                descriptor.as_mut_ptr().cast(),
            )
        };
        if written == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    set(DACL_SECURITY_INFORMATION)?;
    // The access list goes first: a file given to another owner may no longer
    // let this user set it.
    let _ = set(GROUP_SECURITY_INFORMATION);
    let _ = set(OWNER_SECURITY_INFORMATION);
    verify_windows_file_access_equivalence(source, destination)
}

/// The SDDL text of a file's owner, group and access list.
#[cfg(windows)]
pub(super) fn windows_security_sddl(path: &Path) -> io::Result<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    };

    const OBSERVED_CONTRACT: u32 =
        OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

    struct LocalSecurityString(*mut u16);
    impl Drop for LocalSecurityString {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0.cast());
                }
            }
        }
    }

    let mut descriptor = read_windows_file_security(path)?;
    let mut text = std::ptr::null_mut();
    let mut text_len = 0_u32;
    let converted = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.as_mut_ptr().cast(),
            SDDL_REVISION_1,
            OBSERVED_CONTRACT,
            &mut text,
            &mut text_len,
        )
    };
    if converted == 0 {
        return Err(io::Error::last_os_error());
    }
    let allocation = LocalSecurityString(text);
    if allocation.0.is_null() {
        return Err(io::Error::other(
            "Windows returned a null canonical security descriptor",
        ));
    }
    let text_len = usize::try_from(text_len)
        .map_err(|_| io::Error::other("Windows security descriptor length overflow"))?;
    let mut sddl =
        String::from_utf16(unsafe { std::slice::from_raw_parts(allocation.0, text_len) })
            .map_err(|_| io::Error::other("Windows returned a malformed security descriptor"))?;
    while sddl.ends_with('\0') {
        sddl.pop();
    }
    Ok(sddl)
}

/// Drop the DACL provenance bits from a canonical descriptor.
///
/// `SetFileSecurityW` preserves every inherited ACE but Windows may not copy
/// the `SE_DACL_AUTO_INHERITED` / `SE_DACL_AUTO_INHERIT_REQ` bookkeeping bits
/// onto the sibling. Those bits record how the ACL was produced; they do not
/// change the owner, group, ACE order, inheritance flags, or effective access
/// that `ReplaceFileW` must preserve.
#[cfg(windows)]
pub(super) fn without_dacl_provenance_flags(mut canonical: String) -> String {
    if let Some(dacl_start) = canonical.find("D:") {
        let flags_start = dacl_start + 2;
        // A DACL that states no ACEs still states its control flags, so the
        // run of flags ends at the first ACE or at the end of the descriptor.
        // Only owner, group, and DACL are ever requested, so nothing but ACEs
        // can follow.
        let flags_end = canonical[flags_start..]
            .find('(')
            .map_or(canonical.len(), |offset| flags_start + offset);
        let flags = canonical[flags_start..flags_end]
            .replace("AI", "")
            .replace("AR", "");
        canonical.replace_range(flags_start..flags_end, &flags);
    }
    canonical
}

#[cfg(windows)]
fn verify_windows_file_access_equivalence(source: &Path, destination: &Path) -> io::Result<()> {
    fn access_list(path: &Path) -> io::Result<String> {
        let sddl = windows_security_sddl(path).map(without_dacl_provenance_flags)?;
        Ok(sddl
            .find("D:")
            .map_or_else(String::new, |start| sddl[start..].to_owned()))
    }

    let expected = access_list(source)?;
    let actual = access_list(destination)?;
    if actual != expected {
        return Err(io::Error::other(format!(
            "the access list of '{}' ({actual}) is not that of '{}' ({expected})",
            destination.display(),
            source.display()
        )));
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn move_no_replace_raw(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let from = wide(from);
    let to = wide(to);
    past_other_readers(|| {
        let moved = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) };
        if moved == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
}

#[cfg(windows)]
pub(super) fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
