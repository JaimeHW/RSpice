//! Tests for atomic publication and crash recovery.
//!
//! The suite asserts what must survive an interrupted write: only the target
//! is left behind, no lease or recovery artifact leaks, and an existing
//! file's mode is preserved across replacement. These are the invariants a
//! partially-completed publication would break.

use super::*;
use unix_recovery::{DISK, TestDisk};

thread_local! {
    /// The bytes read from disk to be compared with a digest.
    static HASHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) fn note_hashed(bytes: usize) {
    HASHED.set(HASHED.get() + bytes as u64);
}

/// A save compares what is on disk with what it expects before it writes and
/// before it replaces the file, each version in the journal once it is
/// written, and both once more when they have changed places.
#[cfg(windows)]
#[test]
fn a_save_reads_the_file_back_only_where_it_can_have_changed() {
    let root = unique_temp_dir("reads-back");
    let target = root.join("state.json");
    let version = |byte: u8| vec![byte; 1_000_000];
    std::fs::write(&target, version(b'a')).expect("write the file");
    let before = Sha256::digest(version(b'a')).into();
    HASHED.set(0);
    compare_exchange_bytes(&target, ExpectedContent::Digest(before), &version(b'b'))
        .expect("the save goes through");
    assert_eq!(HASHED.get(), 6 * 1_000_000);
    assert_eq!(std::fs::read(&target).expect("read"), version(b'b'));
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn rename_changes_case_and_preserves_distinct_directory_entries() {
    let root = unique_temp_dir("rename");
    let from = root.join("b.cir");
    let to = root.join("B.cir");
    std::fs::write(&from, b"deck").expect("write deck");
    rename_no_replace(&from, &to).expect("change the case");
    // On a case-insensitive disk both spellings still read the same bytes.
    assert_only_target(&root, &to);

    let other = root.join("other.cir");
    // On a case-sensitive disk even the old spelling can now be a second
    // directory entry for the same file.
    let link = if from.exists() {
        root.join("link.cir")
    } else {
        from
    };
    std::fs::write(&other, b"another deck").expect("write another deck");
    std::fs::hard_link(&to, &link).expect("link the deck");
    for taken in [&other, &link] {
        let error = rename_no_replace(&to, taken).expect_err("name already taken");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }
    assert_eq!(std::fs::read(&to).unwrap(), b"deck");
    assert_eq!(std::fs::read(&link).unwrap(), b"deck");
    assert_eq!(std::fs::read(&other).unwrap(), b"another deck");
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(unix)]
#[test]
fn rename_respects_both_dangling_links_and_links_to_the_source() {
    let root = unique_temp_dir("rename-links");
    let from = root.join("deck.cir");
    std::fs::write(&from, b"deck").expect("write deck");
    let missing = root.join("missing");
    for (name, target) in [("link", &from), ("dangling", &missing)] {
        let to = root.join(name);
        std::os::unix::fs::symlink(target, &to).expect("link the deck");
        let error = rename_no_replace(&from, &to).expect_err("name already taken");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_link(&to).unwrap(), *target);
        assert_eq!(std::fs::read(&from).unwrap(), b"deck");
    }
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn failed_staging_preserves_target_and_removes_unique_temp() {
    let root = unique_temp_dir("failed-stage");
    let target = root.join("state.json");
    std::fs::write(&target, b"durable predecessor").expect("write predecessor");

    let result = atomic_write_with::<io::Error>(&target, |file| {
        file.write_all(b"partial successor")?;
        Err(io::Error::other("injected serializer failure"))
    });

    assert!(result.is_err());
    assert_eq!(
        std::fs::read(&target).expect("read predecessor"),
        b"durable predecessor"
    );
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn successful_publication_replaces_target_without_fixed_temp_names() {
    let root = unique_temp_dir("success");
    let target = root.join("state.json");
    std::fs::write(&target, b"old").expect("write predecessor");

    atomic_write_bytes(&target, b"new durable bytes").expect("publish successor");

    assert_eq!(
        std::fs::read(&target).expect("read successor"),
        b"new durable bytes"
    );
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn compare_exchange_rejects_external_change_without_touching_target() {
    let root = unique_temp_dir("cas-conflict");
    let target = root.join("state.json");
    std::fs::write(&target, b"accepted").expect("write accepted bytes");
    let accepted: [u8; 32] = Sha256::digest(b"accepted").into();
    std::fs::write(&target, b"external revision").expect("write external revision");

    let result = compare_exchange_bytes(
        &target,
        ExpectedContent::Digest(accepted),
        b"local successor",
    );

    assert!(matches!(result, Err(CompareExchangeError::Conflict { .. })));
    assert_eq!(
        std::fs::read(&target).expect("read target"),
        b"external revision"
    );
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// A publication expecting a file in place, in a folder gone with it, makes no folder.
#[test]
fn compare_exchange_expecting_a_file_makes_no_folder_for_it() {
    let root = unique_temp_dir("cas-folder-gone");
    let folder = root.join("moved");
    let accepted: [u8; 32] = Sha256::digest(b"accepted").into();

    let result = compare_exchange_bytes(
        &folder.join("state.json"),
        ExpectedContent::Digest(accepted),
        b"local successor",
    );

    assert!(matches!(
        result,
        Err(CompareExchangeError::Conflict { actual: None, .. })
    ));
    assert!(!folder.exists(), "the folder is not made again");
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn compare_exchange_publishes_exact_successor_and_releases_predecessor_evidence() {
    let root = unique_temp_dir("cas-success");
    let target = root.join("state.json");
    std::fs::write(&target, b"accepted").expect("write accepted bytes");
    let accepted: [u8; 32] = Sha256::digest(b"accepted").into();

    compare_exchange_bytes(
        &target,
        ExpectedContent::Digest(accepted),
        b"verified successor",
    )
    .expect("publish exact successor");

    assert_eq!(
        std::fs::read(&target).expect("read successor"),
        b"verified successor"
    );
    #[cfg(windows)]
    assert_no_windows_recovery_artifacts(&target);
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// A streamed publication writes what its writer makes, piece by piece, and
/// answers the digest of exactly that; a writer that stops leaves the
/// destination as it was.
#[test]
fn compare_exchange_with_publishes_what_its_writer_streams() {
    let root = unique_temp_dir("cas-stream");
    let target = root.join("state.json");
    std::fs::write(&target, b"accepted").expect("write accepted bytes");
    let accepted: [u8; 32] = Sha256::digest(b"accepted").into();

    let stopped = compare_exchange_with(&target, ExpectedContent::Digest(accepted), |writer| {
        writer.write_all(b"half a file")?;
        Err(io::Error::other("the writer stopped"))
    });
    assert!(stopped.is_err(), "a writer that stops publishes nothing");
    assert_eq!(std::fs::read(&target).expect("read target"), b"accepted");
    assert_only_target(&root, &target);

    let pieces = (0..10_000)
        .map(|index| format!("line {index}\n").into_bytes())
        .collect::<Vec<_>>();
    let digest = compare_exchange_with(&target, ExpectedContent::Digest(accepted), |writer| {
        for piece in &pieces {
            writer.write_all(piece)?;
        }
        Ok(())
    })
    .expect("publish the stream");
    let expected = pieces.concat();
    assert_eq!(std::fs::read(&target).expect("read successor"), expected);
    assert_eq!(digest, <[u8; 32]>::from(Sha256::digest(&expected)));
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// Every pathname a publication derives hangs off the destination's parent,
/// and the longest of them — a lease name carrying a staging suffix — adds 126
/// characters to it. The classic Windows pathname limit would refuse those
/// derivations for any parent deep enough, so a destination must be named in
/// the form that limit exempts; otherwise how deeply a user filed a project
/// decides whether it can be saved at all.
#[cfg(windows)]
#[test]
fn publication_completes_where_the_derived_pathnames_outgrow_the_windows_limit() {
    // A lease name is 85 characters and a staging suffix adds 41 more.
    const DERIVED_SIDECAR_LEN: usize = 126;
    // The longest pathname a non-verbatim spelling may reach.
    const LEGACY_PATH_LIMIT: usize = 259;
    // How far past that limit the deepest derivation must reach, so the fixture
    // proves the property instead of sitting on its boundary.
    const REQUIRED_OVERRUN: usize = 64;

    let root = unique_temp_dir("deep-destination");
    // The fixture nests to its own depth rather than inheriting one: on a
    // machine whose temporary directory is short, every derived pathname would
    // otherwise fit under the limit and this would assert nothing.
    let mut parent = root.clone();
    while parent.as_os_str().len() + 1 + DERIVED_SIDECAR_LEN < LEGACY_PATH_LIMIT + REQUIRED_OVERRUN
    {
        parent = parent.join("nested-project-directory");
    }
    std::fs::create_dir_all(&parent).expect("create the deep destination directory");
    let target = parent.join("state.json");

    atomic_write_bytes(&target, b"deep predecessor").expect("publish predecessor");
    let accepted = observe_expected_content(&target).expect("observe published predecessor");
    compare_exchange_bytes(&target, accepted, b"deep successor").expect("publish successor");

    assert_eq!(
        std::fs::read(&target).expect("read successor"),
        b"deep successor"
    );
    assert_no_windows_recovery_artifacts(&target);
    assert_only_target(&parent, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// The half of a Windows security descriptor that compare-and-exchange owns.
///
/// `ReplaceFileW` does not carry the predecessor's descriptor over wholesale:
/// it re-derives the inherited ACEs from the destination directory as it
/// publishes, so the inherited half of the published file describes that
/// directory rather than the file that was replaced. Asserting whole-
/// descriptor equality therefore asserts a property of the ambient directory,
/// which is why the earlier form of this test held on a developer profile and
/// failed on the CI runner's.
///
/// What publication does owe the predecessor is its explicit contract: the
/// owner, the group, and the ACEs the file states in its own right, which
/// `compare_exchange_bytes` stages onto the successor before the replace.
///
/// Proving that needs a predecessor holding something a freshly created
/// sibling cannot inherit. Without the distinguishing ACE below, the
/// predecessor and the staged temporary inherit identical descriptors from the
/// one directory they share, and the assertion passes even with the staging
/// step deleted outright.
#[cfg(windows)]
#[test]
fn compare_exchange_preserves_the_existing_windows_security_contract() {
    const DISTINGUISHING_ACE: &str = "(A;;FR;;;WD)";

    let root = unique_temp_dir("cas-windows-security");
    let target = root.join("state.json");
    std::fs::write(&target, b"accepted").expect("write predecessor");
    grant_explicit_windows_ace(&target, DISTINGUISHING_ACE);

    let predecessor = windows_security_sddl(&target).expect("read predecessor contract");
    assert!(
        explicit_aces(&predecessor)
            .iter()
            .any(|ace| ace == DISTINGUISHING_ACE),
        "the fixture must hold an explicit ACE that a staged sibling cannot inherit: {predecessor}"
    );
    let accepted: [u8; 32] = Sha256::digest(b"accepted").into();

    compare_exchange_bytes(
        &target,
        ExpectedContent::Digest(accepted),
        b"verified successor",
    )
    .expect("publish successor with predecessor security");

    let successor = windows_security_sddl(&target).expect("read successor contract");
    assert_eq!(
        security_header(&successor),
        security_header(&predecessor),
        "owner, group, and DACL control must survive publication\n{predecessor}\n{successor}"
    );
    assert_eq!(
        explicit_aces(&successor),
        explicit_aces(&predecessor),
        "explicit access must survive publication\n{predecessor}\n{successor}"
    );
    assert_eq!(
        std::fs::read(&target).expect("read successor"),
        b"verified successor"
    );
    assert_no_windows_recovery_artifacts(&target);
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// A folder outside the user's own, such as C:\work or a shared folder, lets
/// its users create, change and delete files and withholds the rights to give
/// one an owner, and on a share to change its access list. A file there is
/// saved again and again, keeps the access it was given while that can be
/// copied, and otherwise takes what the folder hands down.
#[cfg(windows)]
#[test]
fn a_folder_that_grants_only_modify_takes_every_save() {
    // Without an entry of its own, a file's owner may change its access list.
    for (label, owner_rights) in [
        ("modify-only", None),
        ("modify-only-owner-too", Some("*S-1-3-4:(OI)(CI)M")),
    ] {
        let root = unique_temp_dir(label);
        let user = std::env::var("USERNAME").expect("Windows names the user");
        let mut grant = std::process::Command::new("icacls");
        grant
            .arg(&root)
            .args(["/inheritance:r", "/grant:r"])
            .arg(format!("{user}:(OI)(CI)M"));
        if let Some(owner_rights) = owner_rights {
            grant.arg(owner_rights);
        }
        let granted = grant.output().expect("icacls runs");
        assert!(granted.status.success(), "{granted:?}");

        let target = root.join("amp.rspiceproj");
        std::fs::write(&target, b"0").expect("the first save");
        let inherited = access_entries(&target);
        for save in 1_u8..4 {
            compare_exchange_bytes(
                &target,
                ExpectedContent::Digest(Sha256::digest([b'0' + save - 1]).into()),
                &[b'0' + save],
            )
            .expect("a save over the file");
        }
        atomic_write_bytes(&target, b"exported").expect("an export over the file");
        assert_eq!(std::fs::read(&target).expect("read"), b"exported");
        assert_eq!(access_entries(&target), inherited, "{label}");
        assert_no_windows_recovery_artifacts(&target);
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// The entries of a file's access list, without the note of where each came
/// from.
#[cfg(windows)]
fn access_entries(path: &Path) -> Vec<String> {
    windows_security_sddl(path)
        .expect("read the access list")
        .split('(')
        .skip(1)
        .map(|entry| entry.replacen(";ID;", ";;", 1))
        .collect()
}

/// Add one explicit ACE to whatever `path` inherited, leaving the inherited
/// ACEs and their order alone. An explicit allow precedes the inherited allows
/// in canonical order, so it is prepended.
#[cfg(windows)]
fn grant_explicit_windows_ace(path: &Path, ace: &str) {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SetFileSecurityW;
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let current = windows_security_sddl(path).expect("read fixture contract");
    let dacl = current
        .find("D:")
        .expect("fixture descriptor states a DACL");
    let first_ace = current[dacl..]
        .find('(')
        .map_or(current.len(), |offset| dacl + offset);
    let requested = format!(
        "{}{ace}{}",
        &current[dacl..first_ace],
        &current[first_ace..]
    );

    let text = requested
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<u16>>();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    assert!(
        converted != 0,
        "build '{requested}': {}",
        io::Error::last_os_error()
    );
    let applied =
        unsafe { SetFileSecurityW(wide(path).as_ptr(), DACL_SECURITY_INFORMATION, descriptor) };
    let failure = io::Error::last_os_error();
    unsafe { LocalFree(descriptor.cast()) };
    assert!(applied != 0, "apply '{requested}': {failure}");
}

/// The owner, group, and DACL control a descriptor declares, without the
/// provenance bits Windows rewrites as it publishes.
#[cfg(windows)]
fn security_header(sddl: &str) -> String {
    let header = sddl.find('(').map_or(sddl, |first_ace| &sddl[..first_ace]);
    without_dacl_provenance_flags(header.to_owned())
}

/// The ACEs a descriptor states in its own right, excluding the inherited half
/// that Windows re-derives from the parent directory on every publication.
#[cfg(windows)]
fn explicit_aces(sddl: &str) -> Vec<String> {
    let mut explicit = Vec::new();
    let mut rest = sddl;
    while let Some(open) = rest.find('(') {
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let ace = &rest[open..=open + close];
        let inherited = ace
            .trim_matches(['(', ')'])
            .split(';')
            .nth(1)
            .is_some_and(|flags| flags.contains("ID"));
        if !inherited {
            explicit.push(ace.to_owned());
        }
        rest = &rest[open + close + 1..];
    }
    explicit
}

#[cfg(windows)]
#[test]
fn replace_failure_recovery_covers_every_documented_postcondition() {
    use ObservedFileRole::{Missing, Other, Replaced, Replacement, Unreadable};
    use ReplaceFailureRecovery::{
        InputIntact, RestoreBackupIntoReplaced, RestoreCompletedReplacement, Uncertain,
    };

    let cases = [
        (
            "1175 unable to open replacement keeps both named inputs",
            ReplaceObservation {
                replaced: Replaced,
                replacement: Replacement,
                backup: Missing,
            },
            InputIntact,
        ),
        (
            "1176 failure with a requested backup keeps both named inputs",
            ReplaceObservation {
                replaced: Replaced,
                replacement: Replacement,
                backup: Missing,
            },
            InputIntact,
        ),
        (
            "1176 failure without backup evidence is indeterminate",
            ReplaceObservation {
                replaced: Missing,
                replacement: Replacement,
                backup: Missing,
            },
            Uncertain,
        ),
        (
            "1177 partial merge with backup can restore the replaced path",
            ReplaceObservation {
                replaced: Missing,
                replacement: Replacement,
                backup: Replaced,
            },
            RestoreBackupIntoReplaced,
        ),
        (
            "1177 partial merge without backup evidence is indeterminate",
            ReplaceObservation {
                replaced: Missing,
                replacement: Replacement,
                backup: Missing,
            },
            Uncertain,
        ),
        (
            "other documented errors leave both named inputs unchanged",
            ReplaceObservation {
                replaced: Replaced,
                replacement: Replacement,
                backup: Missing,
            },
            InputIntact,
        ),
        (
            "failure reported after a complete replacement is rolled back",
            ReplaceObservation {
                replaced: Replacement,
                replacement: Missing,
                backup: Replaced,
            },
            RestoreCompletedReplacement,
        ),
        (
            "unreadable or foreign bytes are never guessed away",
            ReplaceObservation {
                replaced: Unreadable,
                replacement: Other,
                backup: Replaced,
            },
            Uncertain,
        ),
    ];

    for (label, observation, expected) in cases {
        assert_eq!(
            replacement_failure_recovery(observation),
            expected,
            "{label}"
        );
    }
}

/// A publication ended at any point is settled by what the target holds: it
/// keeps or gets back one whole version, a save goes through afterwards, and
/// nothing the settlement understood is left beside it. That holds as well
/// where the folder was moved or renamed after the crash.
#[cfg(windows)]
#[test]
fn every_interrupted_publication_settles_and_the_next_save_goes_through() {
    use PublicationResolution::{Aborted, Committed};

    /// What the interrupted publication left at the target and under the two
    /// names it moves files to, how its journal is marked, and what the
    /// target holds once settled.
    struct Interrupted {
        when: &'static str,
        marker: Option<PublicationResolution>,
        target: Option<&'static [u8]>,
        backup: Option<&'static [u8]>,
        rollback: Option<&'static [u8]>,
        settled: Option<&'static [u8]>,
    }
    const OLD: &[u8] = b"the version before";
    const NEW: &[u8] = b"the version being saved";
    const OTHER: &[u8] = b"what git wrote since";
    let point = |when, marker, target, backup, rollback, settled| Interrupted {
        when,
        marker,
        target,
        backup,
        rollback,
        settled,
    };
    let points = [
        point(
            "before the replacement",
            None,
            Some(OLD),
            None,
            None,
            Some(OLD),
        ),
        point(
            "with the old file moved aside",
            None,
            None,
            Some(OLD),
            None,
            Some(OLD),
        ),
        point(
            "after the replacement",
            None,
            Some(NEW),
            Some(OLD),
            None,
            Some(NEW),
        ),
        point(
            "once the backup is gone",
            None,
            Some(NEW),
            None,
            None,
            Some(NEW),
        ),
        point(
            "during a rollback",
            None,
            None,
            Some(OLD),
            Some(NEW),
            Some(OLD),
        ),
        point(
            "after a rollback",
            None,
            Some(OLD),
            None,
            Some(NEW),
            Some(OLD),
        ),
        point(
            "after a rollback is marked",
            Some(Aborted),
            Some(OLD),
            None,
            Some(NEW),
            Some(OLD),
        ),
        point(
            "once committed",
            Some(Committed),
            Some(NEW),
            Some(OLD),
            None,
            Some(NEW),
        ),
        point(
            "once cleaned up but for the journal",
            Some(Committed),
            Some(NEW),
            None,
            None,
            Some(NEW),
        ),
        point(
            "committed, then changed",
            Some(Committed),
            Some(OTHER),
            Some(OLD),
            None,
            Some(OTHER),
        ),
        point(
            "committed, then put back",
            Some(Committed),
            Some(OLD),
            None,
            None,
            Some(OLD),
        ),
        point(
            "committed, then deleted",
            Some(Committed),
            None,
            None,
            None,
            None,
        ),
        point(
            "rolled back, then changed",
            Some(Aborted),
            Some(OTHER),
            None,
            None,
            Some(OTHER),
        ),
        point("prepared, then deleted", None, None, None, None, None),
    ];
    let in_place = points.iter().map(|point| (point, false));
    let moved = points.iter().map(|point| (point, true));
    for (point, folder_moved) in in_place.chain(moved) {
        let Interrupted {
            when,
            marker,
            target: left,
            backup,
            rollback,
            settled,
        } = *point;
        let mut root = unique_temp_dir("interrupted-publication");
        let mut target = internal_target(&root);
        let staged = root.join("staged.json");
        std::fs::write(&target, OLD).expect("write the version before");
        std::fs::write(&staged, NEW).expect("write the version being saved");
        let active = install_windows_recovery_bundle(
            &target,
            &staged,
            Sha256::digest(OLD).into(),
            Sha256::digest(NEW).into(),
        )
        .expect("the journal is written");
        std::fs::remove_file(&staged).expect("the staged file is used up");
        if let Some(marker) = marker {
            append_windows_recovery_resolution(&active, marker).expect("the journal is marked");
        }
        for (path, held) in [
            (target.clone(), left),
            (
                recovery_backup_path(&target, active.record.backup_id),
                backup,
            ),
            (
                recovery_rollback_path(&target, active.record.backup_id),
                rollback,
            ),
        ] {
            match held {
                Some(bytes) => std::fs::write(&path, bytes).expect("lay out the crash"),
                None => drop(std::fs::remove_file(&path)),
            }
        }
        if folder_moved {
            let there = unique_temp_dir("interrupted-publication-moved").join("renamed");
            std::fs::rename(&root, &there).expect("the folder is moved");
            root = there;
            target = internal_target(&root);
        }

        reconcile_publication(&target).unwrap_or_else(|error| panic!("{when}: {error}"));
        assert_eq!(std::fs::read(&target).ok().as_deref(), settled, "{when}");
        assert_no_windows_recovery_artifacts(&target);
        let expected = settled.map_or(ExpectedContent::Missing, |bytes| {
            ExpectedContent::Digest(Sha256::digest(bytes).into())
        });
        compare_exchange_bytes(&target, expected, b"the next save")
            .unwrap_or_else(|error| panic!("{when}: {error}"));
        assert_eq!(
            std::fs::read(&target).expect("read"),
            b"the next save",
            "{when}"
        );
        assert_only_target(&root, &target);
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// A file another program wrote after its save was interrupted is kept as it
/// is, and both versions of that save stay, under a name no save reads.
#[cfg(windows)]
#[test]
fn a_file_written_after_its_save_was_interrupted_is_kept_and_so_is_the_save() {
    let root = unique_temp_dir("interrupted-then-written");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    std::fs::write(&target, b"before").expect("write predecessor");
    std::fs::write(&staged, b"after").expect("write successor");
    let active = install_windows_recovery_bundle(
        &target,
        &staged,
        Sha256::digest(b"before").into(),
        Sha256::digest(b"after").into(),
    )
    .expect("install prepared bundle");
    let journal = std::fs::read(&active.path).expect("read the journal");
    std::fs::write(&target, b"from git").expect("another program writes the file");

    reconcile_publication(&target).expect("the file opens");
    assert_eq!(std::fs::read(&target).expect("read"), b"from git");
    compare_exchange_bytes(
        &target,
        ExpectedContent::Digest(Sha256::digest(b"from git").into()),
        b"the next save",
    )
    .expect("the file saves");
    let aside = path_with_suffix(
        &target,
        &format!("{RECOVERY_INTERRUPTED_SUFFIX}{}", active.record.transaction),
    );
    assert_eq!(
        std::fs::read(&aside).expect("both versions are kept"),
        journal
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// Open `path` as a program that agrees to other readers and to nothing else.
#[cfg(windows)]
fn read_as_a_backup_program_does(path: &Path) -> File {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .expect("the file is opened for reading")
}

/// A backup program that has the project open for a moment delays a save and
/// does not fail it. One that keeps it open fails the save with the file as it
/// was, after one wait for all the save does, and the save goes through once
/// the program lets go.
#[cfg(windows)]
#[test]
fn a_save_waits_for_a_program_reading_the_file_and_can_be_repeated() {
    let root = unique_temp_dir("save-while-read");
    let target = root.join("amp.rspiceproj");
    std::fs::write(&target, b"one").expect("write");
    let digest = |bytes: &[u8]| ExpectedContent::Digest(Sha256::digest(bytes).into());

    let reader = read_as_a_backup_program_does(&target);
    let letting_go = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(reader);
    });
    compare_exchange_bytes(&target, digest(b"one"), b"two").expect("the save waits");
    letting_go.join().expect("the reader ends");

    let reader = read_as_a_backup_program_does(&target);
    let save = OneSave::begin();
    let since = std::time::Instant::now();
    for _ in 0..2 {
        compare_exchange_bytes(&target, digest(b"two"), b"three")
            .expect_err("the file is still in use");
    }
    let error = compare_exchange_bytes(&target, digest(b"two"), b"three")
        .expect_err("the file is still in use");
    let waited = since.elapsed();
    drop(save);
    assert!(waited >= OTHER_READERS_PATIENCE, "{waited:?}");
    assert!(waited < OTHER_READERS_PATIENCE * 2, "{waited:?}");
    assert!(
        matches!(&error, CompareExchangeError::Io(error) if is_held_elsewhere(error)),
        "{error}"
    );
    assert_eq!(std::fs::read(&target).expect("read"), b"two");
    drop(reader);
    compare_exchange_bytes(&target, digest(b"two"), b"three").expect("the save is repeated");
    assert_eq!(std::fs::read(&target).expect("read"), b"three");
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// Once the new version is in place the save has succeeded, whichever of its
/// files another program is reading: what cannot be removed goes with the
/// next save, and until then is never taken for a save that failed.
#[cfg(windows)]
#[test]
fn a_program_reading_what_a_finished_save_leaves_does_not_fail_it() {
    for held in ["the file", "the backup", "the journal"] {
        let root = unique_temp_dir("cleanup-while-read");
        let target = internal_target(&root);
        let staged = root.join("staged.json");
        std::fs::write(&target, b"before").expect("write predecessor");
        std::fs::write(&staged, b"after").expect("write successor");
        let after = Sha256::digest(b"after").into();
        let displaced = publish_retaining_predecessor(
            &staged,
            &target,
            Some(Sha256::digest(b"before").into()),
            after,
        )
        .expect("the new version is in place")
        .expect("the old one was moved aside");
        let journal = select_active_windows_recovery(&target)
            .expect("the journal reads")
            .expect("the journal is there");
        let reader = read_as_a_backup_program_does(match held {
            "the file" => &target,
            "the backup" => &displaced.path,
            _ => &journal.path,
        });

        resolve_publication_recovery(
            &target,
            Some(&displaced.path),
            after,
            PublicationResolution::Committed,
        )
        .expect("a marker that cannot be written fails nothing");
        clear_publication_evidence(&target, Some(&displaced.path));
        reconcile_publication(&target).expect("the project opens while it is read");
        assert_eq!(std::fs::read(&target).expect("read"), b"after", "{held}");

        drop(reader);
        compare_exchange_bytes(&target, ExpectedContent::Digest(after), b"next")
            .unwrap_or_else(|error| panic!("{held}: {error}"));
        assert_eq!(std::fs::read(&target).expect("read"), b"next", "{held}");
        assert_only_target(&root, &target);
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// A version another program wrote in the instant before the replacement is
/// put back, and the save says the file changed.
#[cfg(windows)]
#[test]
fn a_change_made_as_the_file_is_replaced_is_put_back() {
    let root = unique_temp_dir("last-instant-change");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    std::fs::write(&target, b"before").expect("write predecessor");
    std::fs::write(&staged, b"after").expect("write successor");
    let before = Sha256::digest(b"before").into();
    let after = Sha256::digest(b"after").into();
    let active = install_windows_recovery_bundle(&target, &staged, before, after)
        .expect("install prepared bundle");
    std::fs::write(&target, b"at the last instant").expect("another program writes the file");
    let path = recovery_backup_path(&target, active.record.backup_id);
    let digest = replace_file_checked(&target, &staged, &path, before, after)
        .expect("the file is replaced, and what it held is known");
    let displaced = Displaced { path, digest };

    let error = rollback_conflict(&target, &displaced, ExpectedContent::Digest(before), after);
    assert!(
        matches!(error, CompareExchangeError::Conflict { actual, .. } if actual == Some(digest)),
        "{error}"
    );
    assert_eq!(
        std::fs::read(&target).expect("read"),
        b"at the last instant"
    );
    assert_only_target(&root, &target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(windows)]
#[test]
fn recovery_resolution_torn_at_every_byte_remains_prepared() {
    let root = unique_temp_dir("torn-resolution");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    let before = b"sealed predecessor";
    let after = b"sealed successor";
    std::fs::write(&target, before).expect("write predecessor");
    std::fs::write(&staged, after).expect("write successor");
    let before_digest = Sha256::digest(before).into();
    let after_digest = Sha256::digest(after).into();
    let active = install_windows_recovery_bundle(&target, &staged, before_digest, after_digest)
        .expect("install bundle");
    let base = std::fs::read(&active.path).expect("read prepared bundle");
    let trailer = encode_recovery_resolution(&active.record, PublicationResolution::Committed);

    for prefix_len in 0..RECOVERY_RESOLUTION_LEN {
        let mut torn = base.clone();
        torn.extend_from_slice(&trailer[..prefix_len]);
        std::fs::write(&active.path, torn).expect("write torn resolution");
        let record = read_windows_recovery_record(&active.path)
            .expect("read torn bundle")
            .expect("bundle exists");
        assert_eq!(
            record.state,
            RecoveryRecordState::Prepared,
            "resolution prefix length {prefix_len}"
        );
    }

    let mut complete = base;
    complete.extend_from_slice(&trailer);
    std::fs::write(&active.path, complete).expect("write complete resolution");
    assert_eq!(
        read_windows_recovery_record(&active.path)
            .expect("read complete bundle")
            .expect("bundle exists")
            .state,
        RecoveryRecordState::Resolved(PublicationResolution::Committed)
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(windows)]
#[test]
fn recovery_slots_never_replace_an_occupied_or_invalid_inactive_slot() {
    let root = unique_temp_dir("slot-generations");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    std::fs::write(&target, b"before").expect("write predecessor");
    std::fs::write(&staged, b"after-one").expect("write successor one");
    let before_digest = Sha256::digest(b"before").into();
    let first_after = Sha256::digest(b"after-one").into();
    let first = install_windows_recovery_bundle(&target, &staged, before_digest, first_after)
        .expect("install first generation");
    assert_eq!((first.slot_index, first.record.generation), (0, 1));
    append_windows_recovery_resolution(&first, PublicationResolution::Aborted)
        .expect("abort first generation");

    std::fs::write(&staged, b"after-two").expect("write successor two");
    let second_after = Sha256::digest(b"after-two").into();
    let second = install_windows_recovery_bundle(&target, &staged, before_digest, second_after)
        .expect("install second generation");
    assert_eq!((second.slot_index, second.record.generation), (1, 2));
    append_windows_recovery_resolution(&second, PublicationResolution::Aborted)
        .expect("abort second generation");

    std::fs::write(&staged, b"after-three").expect("write successor three");
    let third_after = Sha256::digest(b"after-three").into();
    assert!(matches!(
        install_windows_recovery_bundle(&target, &staged, before_digest, third_after),
        Err(PublicationFailure::Safe(_))
    ));

    let inactive = recovery_slot_paths(&target)[0].clone();
    let foreign = b"torn inactive generation";
    std::fs::write(&inactive, foreign).expect("corrupt inactive slot");
    assert!(matches!(
        select_active_windows_recovery(&target),
        Err(PublicationFailure::Uncertain { .. })
    ));
    assert!(matches!(
        install_windows_recovery_bundle(&target, &staged, before_digest, third_after),
        Err(PublicationFailure::Uncertain { .. })
    ));
    assert_eq!(
        std::fs::read(&inactive).expect("read preserved foreign slot"),
        foreign
    );
    assert_eq!(std::fs::read(&target).expect("target unchanged"), b"before");
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(windows)]
#[test]
fn recovery_slot_ambiguity_and_generation_overflow_fail_closed() {
    fn reseal_header(bytes: &mut [u8]) {
        let checksum: [u8; 32] = Sha256::new()
            .chain_update(b"rspice-windows-recovery-header\0v1\0")
            .chain_update(&bytes[..RECOVERY_HEADER_PREFIX_LEN])
            .finalize()
            .into();
        bytes[RECOVERY_HEADER_PREFIX_LEN..RECOVERY_HEADER_LEN].copy_from_slice(&checksum);
    }

    let root = unique_temp_dir("slot-identity");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    std::fs::write(&target, b"before").expect("write predecessor");
    std::fs::write(&staged, b"after").expect("write successor");
    let before_digest = Sha256::digest(b"before").into();
    let after_digest = Sha256::digest(b"after").into();
    let active = install_windows_recovery_bundle(&target, &staged, before_digest, after_digest)
        .expect("install generation");
    let inactive = recovery_slot_paths(&target)[1].clone();
    let original = std::fs::read(&active.path).expect("read active bundle");

    let mut ambiguous = original.clone();
    ambiguous[24..40].copy_from_slice(Uuid::new_v4().as_bytes());
    reseal_header(&mut ambiguous);
    std::fs::write(&inactive, ambiguous).expect("write equal-generation transaction");
    assert!(matches!(
        select_active_windows_recovery(&target),
        Err(PublicationFailure::Uncertain { .. })
    ));

    std::fs::remove_file(&inactive).expect("remove ambiguous slot");
    let mut exhausted = original;
    exhausted[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
    reseal_header(&mut exhausted);
    std::fs::write(&active.path, exhausted).expect("write maximum generation");
    assert!(matches!(
        install_windows_recovery_bundle(&target, &staged, before_digest, after_digest),
        Err(PublicationFailure::Safe(_))
    ));
    assert_eq!(std::fs::read(&target).expect("target unchanged"), b"before");
    assert_eq!(
        select_active_windows_recovery(&target)
            .expect("maximum generation remains valid")
            .expect("active exists")
            .record
            .generation,
        u64::MAX
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(windows)]
#[test]
fn external_edit_after_successful_cas_reconciles_without_stale_record() {
    let root = unique_temp_dir("post-save-external-edit");
    let target = root.join("state.json");
    std::fs::write(&target, b"accepted").expect("write accepted destination");
    compare_exchange_bytes(
        &target,
        ExpectedContent::Digest(Sha256::digest(b"accepted").into()),
        b"saved successor",
    )
    .expect("publish successor");
    assert_no_windows_recovery_artifacts(&target);

    std::fs::write(&target, b"legitimate external edit").expect("write external edit");
    reconcile_publication(&target).expect("reconcile after external edit");
    assert_eq!(
        std::fs::read(&target).expect("read external edit"),
        b"legitimate external edit"
    );
    assert_no_windows_recovery_artifacts(&target);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn expected_content_observation_never_grants_unconditional_overwrite() {
    let root = unique_temp_dir("observe-cas");
    let target = root.join("state.json");
    assert_eq!(
        observe_expected_content(&target).expect("observe missing destination"),
        ExpectedContent::Missing
    );
    std::fs::write(&target, b"accepted bytes").expect("write destination");
    assert_eq!(
        observe_expected_content(&target).expect("observe exact destination"),
        ExpectedContent::Digest(Sha256::digest(b"accepted bytes").into())
    );
    reconcile_publication(&target).expect("explicit reconciliation is idempotent");
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn compare_exchange_requires_missing_destination_when_requested() {
    let root = unique_temp_dir("cas-missing");
    let target = root.join("state.json");
    std::fs::write(&target, b"someone won").expect("write competing file");

    let result = compare_exchange_bytes(&target, ExpectedContent::Missing, b"local successor");

    assert!(matches!(result, Err(CompareExchangeError::Conflict { .. })));
    assert_eq!(std::fs::read(&target).unwrap(), b"someone won");
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn destination_lease_serializes_writers_and_leaves_nothing_once_released() {
    let root = unique_temp_dir("lease");
    let target = internal_target(&root);
    let first = DestinationLease::acquire(&target).expect("acquire first lease");
    assert!(
        lease_path(&target).is_file(),
        "the lock file is there while held"
    );
    assert!(matches!(
        DestinationLease::acquire(&target),
        Err(CompareExchangeError::LeaseBusy(path)) if path == lease_path(&target)
    ));

    drop(first);
    assert_eq!(
        std::fs::read_dir(&root).expect("read fixture").count(),
        0,
        "a released lease leaves no lock file"
    );
    let reacquired = DestinationLease::acquire(&target).expect("reacquire released lease");
    drop(reacquired);
    assert_eq!(std::fs::read_dir(&root).expect("read fixture").count(), 0);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// A lock file a crashed writer left is held by nobody: the next writer
/// takes it over, and it goes when that writer is done. That holds for one
/// left before its header was written, or before the header was on the disk.
#[test]
fn a_lease_a_crashed_writer_left_is_taken_over_and_removed() {
    let root = unique_temp_dir("stale-lease");
    let target = internal_target(&root);
    let header = encode_lease_header(lease_target_binding(&target), Uuid::new_v4());
    for left in [&header[..], &[], &[0; LEASE_HEADER_LEN]] {
        std::fs::write(lease_path(&target), left)
            .expect("leave a lock file as a crashed writer would");

        let taken = DestinationLease::acquire(&target).expect("take the stale lease over");
        drop(taken);

        assert_eq!(
            std::fs::read_dir(&root).expect("read fixture").count(),
            0,
            "the stale lock file is gone with the release"
        );
    }
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// A writer that opened the lock file before its holder let it go finds,
/// once it has the lock, that the name no longer names what it locked, so
/// it never holds a lock on a removed file while another writer holds the
/// file now made there.
#[test]
fn a_writer_that_locks_a_released_lock_file_is_told_to_start_again() {
    let root = unique_temp_dir("released-lease");
    let target = internal_target(&root);
    let held = DestinationLease::acquire(&target).expect("acquire the lease");
    let waiting = open_lease_nofollow(&lease_path(&target)).expect("a second writer opens it");

    drop(held);
    try_lock_exclusive(&waiting).expect("the lock is free once released");

    assert!(
        !lock_file_still_named(&lease_path(&target), &waiting).unwrap_or(false),
        "the released file's name is gone"
    );
    drop(waiting);
    let next = DestinationLease::acquire(&target).expect("a fresh lease is taken");
    drop(next);
    assert_eq!(std::fs::read_dir(&root).expect("read fixture").count(), 0);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn a_new_file_is_published_with_nothing_beside_it_and_never_replaced() {
    let root = unique_temp_dir("publish-new");
    let target = root.join("state.json");

    publish_new_bytes(&target, b"first").expect("publish a new file");
    let again = publish_new_bytes(&target, b"second");

    assert!(matches!(again, Err(error) if error.kind() == io::ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read(&target).expect("read the file"), b"first");
    assert_eq!(
        std::fs::read_dir(&root).expect("read fixture").count(),
        1,
        "no lease or staging file is left beside a write-once file"
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn removing_a_published_file_takes_its_lease_with_it() {
    let root = unique_temp_dir("remove-published");
    let target = root.join("state.json");
    compare_exchange_bytes(&target, ExpectedContent::Missing, b"first").expect("publish");
    compare_exchange_bytes(
        &target,
        ExpectedContent::Digest(Sha256::digest(b"first").into()),
        b"second",
    )
    .expect("replace");

    remove_published(&target).expect("remove the file and its lease");
    remove_published(&target).expect("a file already gone is not a failure");

    assert_eq!(
        std::fs::read_dir(&root).expect("read fixture").count(),
        0,
        "nothing of the retired file is left"
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn foreign_lease_collision_is_rejected_without_modification() {
    let root = unique_temp_dir("foreign-lease");
    let target = internal_target(&root);
    let lease = lease_path(&target);
    let foreign = b"unrelated user data at the collision path";
    std::fs::write(&lease, foreign).expect("write foreign lease collision");

    assert!(matches!(
        DestinationLease::acquire(&target),
        Err(CompareExchangeError::Io(_))
    ));
    assert_eq!(
        std::fs::read(&lease).expect("read foreign collision"),
        foreign
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[test]
fn hard_linked_lease_collision_never_modifies_its_other_name() {
    let root = unique_temp_dir("hard-linked-lease");
    let target = internal_target(&root);
    let victim = root.join("important-user-data.bin");
    let victim_bytes = b"must survive lease acquisition exactly";
    std::fs::write(&victim, victim_bytes).expect("write victim");
    std::fs::hard_link(&victim, lease_path(&target)).expect("create hard-link collision");

    assert!(matches!(
        DestinationLease::acquire(&target),
        Err(CompareExchangeError::Io(_))
    ));
    assert_eq!(std::fs::read(&victim).expect("read victim"), victim_bytes);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// One file has one lease however it was reached, because that lease is the
/// only thing that keeps two writers from publishing over each other. A
/// junction gives a directory a second pathname, so a derivation reading the
/// spelling rather than the file it reaches would hang a second lease name in
/// the very directory the first writer is already holding, and neither writer
/// would exclude the other.
#[cfg(windows)]
#[test]
fn a_junction_spelling_and_the_directory_it_reaches_contend_for_one_lease() {
    let root = unique_temp_dir("junction-identity");
    let real = root.join("real");
    let junction = root.join("junction");
    std::fs::create_dir_all(&real).expect("create the destination directory");
    create_directory_junction(&junction, &real);

    let target = resolved_destination(&real.join("state.json"));
    let through_junction = junction.join("state.json");
    std::fs::write(&target, b"accepted").expect("write destination");

    let held = DestinationLease::acquire(&target).expect("acquire destination lease");
    assert!(
        matches!(
            compare_exchange_bytes(
                &through_junction,
                ExpectedContent::Digest(Sha256::digest(b"accepted").into()),
                b"successor through the junction",
            ),
            Err(CompareExchangeError::LeaseBusy(path)) if path == lease_path(&target)
        ),
        "a writer arriving through the junction must be excluded by the lease already held"
    );
    drop(held);
    assert_eq!(
        std::fs::read(&target).expect("read refused destination"),
        b"accepted"
    );
    assert_eq!(
        lease_path(&resolved_destination(&through_junction)),
        lease_path(&target),
        "both spellings reach one file, so both must derive its one lease"
    );
    assert_only_target(&real, &target);

    std::fs::remove_dir(&junction).expect("remove the junction");
    assert_eq!(
        std::fs::read(&target).expect("read the destination the junction reached"),
        b"accepted",
        "removing a junction removes the second pathname, never the file"
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// Give one directory a second pathname. A junction needs no privilege, so a
/// test may create one wherever it can create a directory.
#[cfg(windows)]
fn create_directory_junction(link: &Path, target: &Path) {
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink");
    assert!(
        output.status.success(),
        "mklink /J '{}' '{}' exited with {}: {}{}",
        link.display(),
        target.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    assert!(
        std::fs::symlink_metadata(link)
            .expect("read the junction's own metadata")
            .file_type()
            .is_symlink(),
        "'{}' must be a reparse point reaching '{}'",
        link.display(),
        target.display()
    );
}

#[cfg(unix)]
#[test]
fn symbolic_link_lease_collision_is_never_followed() {
    use std::os::unix::fs::symlink;

    let root = unique_temp_dir("symlink-lease");
    let target = internal_target(&root);
    let victim = root.join("important-user-data.bin");
    let victim_bytes = b"must survive symlink lease acquisition exactly";
    std::fs::write(&victim, victim_bytes).expect("write victim");
    symlink(&victim, lease_path(&target)).expect("create symlink collision");

    assert!(matches!(
        DestinationLease::acquire(&target),
        Err(CompareExchangeError::Io(_))
    ));
    assert_eq!(std::fs::read(&victim).expect("read victim"), victim_bytes);
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(unix)]
#[test]
fn prepared_unix_exchange_is_rolled_back_during_restart_reconciliation() {
    let root = unique_temp_dir("unix-prepared-exchange");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    let before = b"external predecessor";
    let after = b"uncommitted successor";
    std::fs::write(&target, before).expect("write predecessor");
    std::fs::write(&staged, after).expect("write successor");
    let before_digest = Sha256::digest(before).into();
    let after_digest = Sha256::digest(after).into();
    let (active, backup) =
        prepare_unix_recovery(&staged, &target, Some(before_digest), after_digest)
            .expect("prepare durable recovery");
    exchange_paths_checked(&backup, &target, after_digest, before_digest)
        .expect("simulate crash after exchange");
    // The journal explains the file wherever its folder went since.
    let moved = unique_temp_dir("unix-prepared-exchange-moved").join("renamed");
    std::fs::rename(&root, &moved).expect("the folder is moved");
    let target = internal_target(&moved);

    reconcile_unix_recovery_slots(&target).expect("rollback prepared exchange");

    assert_eq!(std::fs::read(&target).expect("read predecessor"), before);
    assert!(!recovery_backup_path(&target, active.record.backup_id).exists());
    assert_only_target(&moved, &target);
    std::fs::remove_dir_all(moved).expect("remove fixture");
}

#[cfg(unix)]
#[test]
fn prepared_unix_new_target_is_removed_during_restart_reconciliation() {
    let root = unique_temp_dir("unix-prepared-new-target");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    let after = b"uncommitted successor";
    std::fs::write(&staged, after).expect("write successor");
    let after_digest = Sha256::digest(after).into();
    let (active, backup) = prepare_unix_recovery(&staged, &target, None, after_digest)
        .expect("prepare missing-target recovery");
    move_no_replace_checked(&backup, &target, after_digest).expect("simulate crash after publish");

    reconcile_unix_recovery_slots(&target).expect("rollback prepared new target");

    assert!(!target.exists());
    assert!(!backup.exists());
    assert!(!active.path.exists());
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(unix)]
#[test]
fn committed_unix_exchange_survives_restart_and_retires_both_evidence_paths() {
    let root = unique_temp_dir("unix-committed-exchange");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    let before = b"accepted predecessor";
    let after = b"committed successor";
    std::fs::write(&target, before).expect("write predecessor");
    std::fs::write(&staged, after).expect("write successor");
    let before_digest = Sha256::digest(before).into();
    let after_digest = Sha256::digest(after).into();
    let (active, backup) =
        prepare_unix_recovery(&staged, &target, Some(before_digest), after_digest)
            .expect("prepare durable recovery");
    exchange_paths_checked(&backup, &target, after_digest, before_digest)
        .expect("publish successor");
    sync_parent_of(&target).expect("sync publication");
    append_windows_recovery_resolution(&active, PublicationResolution::Committed)
        .expect("commit recovery generation");

    reconcile_unix_recovery_slots(&target).expect("settle committed exchange");

    assert_eq!(std::fs::read(&target).expect("read successor"), after);
    assert!(!backup.exists());
    assert!(!active.path.exists());
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// A file another program wrote, or removed, after its save was interrupted
/// is kept so, and both versions of that save stay under a name no save reads.
#[cfg(unix)]
#[test]
fn a_file_changed_after_its_unix_save_was_interrupted_is_kept_and_so_is_the_save() {
    for since in [Some(&b"foreign bytes"[..]), None] {
        let root = unique_temp_dir("unix-foreign-endpoint");
        let target = internal_target(&root);
        let staged = root.join("staged.json");
        let before = b"accepted predecessor";
        let after = b"uncommitted successor";
        std::fs::write(&target, before).expect("write predecessor");
        std::fs::write(&staged, after).expect("write successor");
        let (active, backup) = prepare_unix_recovery(
            &staged,
            &target,
            Some(Sha256::digest(before).into()),
            Sha256::digest(after).into(),
        )
        .expect("prepare durable recovery");
        let journal = std::fs::read(&active.path).expect("read the journal");
        match since {
            Some(bytes) => std::fs::write(&target, bytes).expect("write external endpoint"),
            None => std::fs::remove_file(&target).expect("remove external endpoint"),
        }

        reconcile_unix_recovery_slots(&target).expect("the file is settled");
        assert_eq!(std::fs::read(&target).ok().as_deref(), since);
        assert!(!backup.exists() && !active.path.exists());
        let aside = path_with_suffix(
            &target,
            &format!("{RECOVERY_INTERRUPTED_SUFFIX}{}", active.record.transaction),
        );
        assert_eq!(
            std::fs::read(&aside).expect("both versions are kept"),
            journal
        );
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// A committed save whose file another program has changed since is over: the
/// file stays and the save's evidence goes.
#[cfg(unix)]
#[test]
fn a_committed_unix_save_leaves_a_later_change_alone() {
    let root = unique_temp_dir("unix-committed-then-changed");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    std::fs::write(&target, b"before").expect("write predecessor");
    std::fs::write(&staged, b"after").expect("write successor");
    let before = Sha256::digest(b"before").into();
    let after = Sha256::digest(b"after").into();
    let (active, backup) = prepare_unix_recovery(&staged, &target, Some(before), after)
        .expect("prepare durable recovery");
    exchange_paths_checked(&backup, &target, after, before).expect("publish successor");
    append_windows_recovery_resolution(&active, PublicationResolution::Committed)
        .expect("commit recovery generation");
    std::fs::write(&target, b"from git").expect("another program writes the file");

    reconcile_unix_recovery_slots(&target).expect("the file is settled");
    assert_eq!(std::fs::read(&target).expect("read"), b"from git");
    assert!(!backup.exists() && !active.path.exists());
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(unix)]
#[test]
fn unix_exchange_captures_and_restores_a_last_instant_external_edit() {
    let root = unique_temp_dir("unix-raced-predecessor");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    let accepted = b"accepted predecessor";
    let external = b"last instant external edit";
    let successor = b"local successor";
    std::fs::write(&target, accepted).expect("write accepted predecessor");
    std::fs::write(&staged, successor).expect("write successor");
    let accepted_digest = Sha256::digest(accepted).into();
    let successor_digest = Sha256::digest(successor).into();
    let (active, backup) =
        prepare_unix_recovery(&staged, &target, Some(accepted_digest), successor_digest)
            .expect("prepare durable recovery");
    std::fs::write(&target, external).expect("race external predecessor");

    exchange_paths_capturing_predecessor(&backup, &target, successor_digest, accepted_digest)
        .expect("capture raced predecessor");
    assert_eq!(std::fs::read(&backup).expect("read capture"), external);
    rollback_retaining_successor(&target, &backup).expect("restore raced predecessor");
    sync_parent_of(&target).expect("sync rollback");
    resolve_unix_recovery_slot(
        &target,
        Some(&backup),
        successor_digest,
        PublicationResolution::Aborted,
    )
    .expect("resolve aborted transaction");
    remove_verified_recovery_sidecar(
        &backup,
        ObservedFileRole::Replacement,
        accepted_digest,
        successor_digest,
    )
    .expect("remove local successor evidence");
    retire_settled_unix_recovery(&target).expect("retire aborted record");

    assert_eq!(
        std::fs::read(&target).expect("read restored edit"),
        external
    );
    assert!(!backup.exists());
    assert!(!active.path.exists());
    std::fs::remove_dir_all(root).expect("remove fixture");
}

#[cfg(unix)]
#[test]
fn unix_failed_exchange_preserves_an_external_deletion_and_restores_staging() {
    let root = unique_temp_dir("unix-raced-deletion");
    let target = internal_target(&root);
    let staged = root.join("staged.json");
    let accepted = b"accepted predecessor";
    let successor = b"local successor";
    std::fs::write(&target, accepted).expect("write accepted predecessor");
    std::fs::write(&staged, successor).expect("write successor");
    let accepted_digest = Sha256::digest(accepted).into();
    let successor_digest = Sha256::digest(successor).into();
    let (active, backup) =
        prepare_unix_recovery(&staged, &target, Some(accepted_digest), successor_digest)
            .expect("prepare durable recovery");
    std::fs::remove_file(&target).expect("race external deletion");
    let error =
        exchange_paths_capturing_predecessor(&backup, &target, successor_digest, accepted_digest)
            .expect_err("exchange must report intact staging");
    let PublicationFailure::Safe(error) = error else {
        panic!("intact staging must be a safe publication failure");
    };
    assert!(matches!(
        abort_unpublished_unix_recovery(
            &staged,
            &target,
            &active,
            &backup,
            successor_digest,
            error,
        ),
        Err(PublicationFailure::Safe(_))
    ));

    assert!(
        !target.exists(),
        "external deletion must not be resurrected"
    );
    assert_eq!(std::fs::read(&staged).expect("read staging"), successor);
    assert!(!backup.exists());
    assert!(!active.path.exists());
    std::fs::remove_dir_all(root).expect("remove fixture");
}

/// The disks that refuse a flagged rename.
const PLAIN_DISKS: [TestDisk; 2] = [TestDisk::WithoutFlags, TestDisk::WithoutFlagsOrLinks];

/// Write to `disk` until the answer is dropped.
fn on_disk(disk: TestDisk) -> impl Drop {
    struct Restored;
    impl Drop for Restored {
        fn drop(&mut self) {
            DISK.set(TestDisk::Complete);
        }
    }
    DISK.set(disk);
    Restored
}

/// Publish `after` over `before` through the Unix steps, which run on every
/// system here, and leave the save as `resolution` ends it.
fn save_by_unix_steps(
    target: &Path,
    before: Option<&[u8]>,
    after: &[u8],
    resolution: PublicationResolution,
) {
    let staged = target.with_file_name("staged.json");
    std::fs::write(&staged, after).expect("write successor");
    let after_digest = Sha256::digest(after).into();
    let displaced = unix_recovery::publish_retaining_predecessor(
        &staged,
        target,
        before.map(|before| Sha256::digest(before).into()),
        after_digest,
    )
    .expect("publish");
    assert_eq!(std::fs::read(target).expect("read"), after);
    let displaced = displaced.map(|displaced| displaced.path);
    assert_eq!(
        displaced
            .as_deref()
            .map(|path| std::fs::read(path).expect("read the file replaced"))
            .as_deref(),
        before
    );
    if let (PublicationResolution::Aborted, Some(displaced)) = (resolution, &displaced) {
        unix_recovery::rollback_retaining_successor(target, displaced).expect("roll back");
    }
    unix_recovery::resolve_unix_recovery_slot(
        target,
        displaced.as_deref(),
        after_digest,
        resolution,
    )
    .expect("resolve");
    if let Some(displaced) = displaced {
        std::fs::remove_file(displaced).expect("remove the evidence");
    }
    unix_recovery::retire_settled_unix_recovery(target).expect("retire");
}

/// A disk that refuses a flagged rename is saved to all the same: a new file,
/// one that replaces another, and one that is taken back, with nothing left
/// beside them.
#[test]
fn a_disk_that_refuses_flagged_renames_is_saved_to_by_plain_ones() {
    for disk in PLAIN_DISKS {
        let _disk = on_disk(disk);
        let root = unique_temp_dir("plain-renames");
        let target = internal_target(&root);

        save_by_unix_steps(&target, None, b"first", PublicationResolution::Committed);
        assert_only_target(&root, &target);
        save_by_unix_steps(
            &target,
            Some(b"first"),
            b"second",
            PublicationResolution::Committed,
        );
        assert_only_target(&root, &target);
        save_by_unix_steps(
            &target,
            Some(b"second"),
            b"third",
            PublicationResolution::Aborted,
        );
        assert_only_target(&root, &target);
        assert_eq!(std::fs::read(&target).expect("read"), b"second");
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// A move without the flag never replaces a file.
#[test]
fn a_plain_move_never_replaces_a_file() {
    for disk in PLAIN_DISKS {
        let _disk = on_disk(disk);
        let root = unique_temp_dir("plain-move");
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::write(&from, b"mine").expect("write");
        std::fs::write(&to, b"theirs").expect("write");

        let refused = unix_recovery::move_no_replace_raw(&from, &to).expect_err("the name is held");

        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&from).expect("read"), b"mine");
        assert_eq!(std::fs::read(&to).expect("read"), b"theirs");
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// While files are exchanged without the flag, whoever opens the project
/// finds one whole version of it.
#[test]
fn a_file_exchanged_by_plain_renames_is_there_to_read_throughout() {
    for disk in PLAIN_DISKS {
        let root = unique_temp_dir("plain-exchange");
        let (target, beside) = (internal_target(&root), root.join("beside"));
        let versions = [vec![b'a'; 200_000], vec![b'b'; 200_000]];
        std::fs::write(&target, &versions[0]).expect("write");
        std::fs::write(&beside, &versions[1]).expect("write");
        let digests = versions
            .each_ref()
            .map(|version| <[u8; 32]>::from(Sha256::digest(version)));
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut reads = 0;
                while !done.load(std::sync::atomic::Ordering::Relaxed) || reads == 0 {
                    let read = std::fs::read(&target).expect("a file is at the name");
                    assert!(versions.contains(&read), "{} bytes", read.len());
                    reads += 1;
                }
            });
            let exchanged = std::panic::catch_unwind(|| {
                let _disk = on_disk(disk);
                for exchange in 0..40 {
                    unix_recovery::exchange_paths_checked(
                        &target,
                        &beside,
                        digests[exchange % 2],
                        digests[(exchange + 1) % 2],
                    )
                    .expect("exchange");
                }
            });
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            reader.join().expect("every read finds a whole version");
            exchanged.expect("every exchange succeeds");
        });
        assert_eq!(std::fs::read_dir(&root).expect("read fixture").count(), 2);
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// A save by plain renames that stopped after any of its steps is taken back
/// when the project is next opened, and nothing of it stays.
#[test]
fn a_save_by_plain_renames_cut_short_at_any_step_is_taken_back() {
    let (before, after) = (&b"accepted predecessor"[..], &b"successor"[..]);
    // What each name holds when the save stops: the project, the name the
    // versions are exchanged through, and the second name.
    for (target_holds, backup_holds, second_holds) in [
        (before, Some(after), Some(before)),
        (before, Some(after), Some(&before[..5])),
        (after, None, Some(before)),
        (after, Some(before), None),
        // The same while a save is taken back.
        (after, Some(before), Some(after)),
        (before, None, Some(after)),
    ] {
        let root = unique_temp_dir("plain-interrupted");
        let target = internal_target(&root);
        let staged = root.join("staged.json");
        let _disk = on_disk(TestDisk::WithoutFlags);
        std::fs::write(&target, before).expect("write predecessor");
        std::fs::write(&staged, after).expect("write successor");
        let (_, backup) = unix_recovery::prepare_unix_recovery(
            &staged,
            &target,
            Some(Sha256::digest(before).into()),
            Sha256::digest(after).into(),
        )
        .expect("prepare");
        std::fs::write(&target, target_holds).expect("write");
        match backup_holds {
            Some(bytes) => std::fs::write(&backup, bytes).expect("write"),
            None => std::fs::remove_file(&backup).expect("remove"),
        }
        if let Some(bytes) = second_holds {
            std::fs::write(
                path_with_suffix(&backup, RECOVERY_SECOND_NAME_SUFFIX),
                bytes,
            )
            .expect("write");
        }

        unix_recovery::reconcile_unix_recovery_slots(&target).expect("take the save back");

        assert_eq!(std::fs::read(&target).expect("read"), before);
        assert_only_target(&root, &target);
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// The first save of a file, cut short while the file has both its names,
/// is taken back too, also where the project is next opened over a disk that
/// has the flag.
#[test]
fn a_first_save_by_plain_renames_cut_short_is_taken_back() {
    for opened_on in [
        TestDisk::WithoutFlags,
        TestDisk::WithoutFlagsOrLinks,
        TestDisk::Complete,
    ] {
        let root = unique_temp_dir("plain-interrupted-new");
        let target = internal_target(&root);
        let staged = root.join("staged.json");
        let saved_on = on_disk(TestDisk::WithoutFlags);
        std::fs::write(&staged, b"successor").expect("write successor");
        let (_, backup) = unix_recovery::prepare_unix_recovery(
            &staged,
            &target,
            None,
            Sha256::digest(b"successor").into(),
        )
        .expect("prepare");
        std::fs::hard_link(&backup, &target).expect("stop between the names");
        drop(saved_on);

        let _disk = on_disk(opened_on);
        unix_recovery::reconcile_unix_recovery_slots(&target).expect("take the save back");

        assert_eq!(std::fs::read_dir(&root).expect("read fixture").count(), 0);
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

/// Every way a project is written works on a disk that refuses a flagged
/// rename, and a file changed since it was read is still not written over.
#[cfg(unix)]
#[test]
fn a_project_is_saved_and_guarded_where_flagged_renames_are_refused() {
    for disk in PLAIN_DISKS {
        let _disk = on_disk(disk);
        let root = unique_temp_dir("plain-project");
        let target = root.join("state.json");
        let holds = |bytes: &[u8]| ExpectedContent::Digest(Sha256::digest(bytes).into());

        compare_exchange_bytes(&target, ExpectedContent::Missing, b"first").expect("create");
        compare_exchange_bytes(&target, holds(b"first"), b"second").expect("save");
        assert!(matches!(
            compare_exchange_bytes(&target, holds(b"first"), b"third"),
            Err(CompareExchangeError::Conflict { .. })
        ));
        assert!(matches!(
            compare_exchange_bytes(&target, ExpectedContent::Missing, b"third"),
            Err(CompareExchangeError::Conflict { .. })
        ));
        assert_eq!(std::fs::read(&target).expect("read"), b"second");
        atomic_write_bytes(&target, b"fourth").expect("write");
        assert_eq!(
            observe_expected_content(&target).expect("open"),
            holds(b"fourth")
        );
        let renamed = root.join("renamed.json");
        rename_no_replace(&target, &renamed).expect("rename");
        assert_eq!(std::fs::read(&renamed).expect("read"), b"fourth");
        assert_only_target(&root, &renamed);
        std::fs::remove_dir_all(root).expect("remove fixture");
    }
}

#[cfg(unix)]
#[test]
fn replacement_preserves_existing_unix_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = unique_temp_dir("permissions");
    let target = root.join("state.json");
    std::fs::write(&target, b"old").expect("write predecessor");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640))
        .expect("set predecessor mode");

    atomic_write_bytes(&target, b"new").expect("publish successor");

    assert_eq!(
        std::fs::metadata(&target)
            .expect("read metadata")
            .permissions()
            .mode()
            & 0o777,
        0o640
    );
    std::fs::remove_dir_all(root).expect("remove fixture");
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "rspice-durable-file-{label}-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("create fixture");
    root
}

/// A destination for a test that drives publication below its entry points.
///
/// An entry point resolves its destination once and derives every lease and
/// recovery pathname from that identity, so a test calling those derivations
/// directly must state the destination the same way; the spelling a fixture
/// happens to hold is one no publication would ever hand them.
fn internal_target(root: &Path) -> PathBuf {
    resolved_destination(&root.join("state.json"))
}

/// Nothing but the destination and live recovery slots may remain.
///
/// Every candidate is a name in one directory, so names are what is compared:
/// a resolved derivation and a fixture spelling reach the same entry by
/// different pathnames.
fn assert_only_target(root: &Path, target: &Path) {
    fn entry_name(path: &Path) -> std::ffi::OsString {
        path.file_name()
            .expect("a publication pathname names an entry")
            .to_os_string()
    }

    let mut actual = std::fs::read_dir(root)
        .expect("read fixture")
        .map(|entry| entry.expect("entry").file_name())
        .collect::<Vec<_>>();
    actual.sort();
    assert_eq!(actual, [entry_name(target)]);
}

#[cfg(windows)]
fn assert_no_windows_recovery_artifacts(target: &Path) {
    for slot in recovery_slot_paths(&resolved_destination(target)) {
        assert!(!slot.exists(), "stale recovery slot: {}", slot.display());
    }
}
