//! The device-local shortcut library store over the product's own commands.

use rspice_app_settings::workbench::shortcuts::library_persistence::*;
use rspice_app_state::state::shortcuts::ShortcutProfileLibrary;
use serde_json::Value;
use std::cell::RefCell;

#[derive(Default)]
struct MemoryStore {
    bytes: RefCell<Option<Vec<u8>>>,
    aside: RefCell<Vec<Vec<u8>>>,
}

impl ShortcutLibraryStore for MemoryStore {
    fn read(&self) -> Result<Option<Vec<u8>>, ShortcutLibraryPersistenceError> {
        Ok(self.bytes.borrow().clone())
    }

    fn compare_exchange(
        &self,
        expected: StoreExpectation,
        bytes: &[u8],
    ) -> Result<(), ShortcutLibraryPersistenceError> {
        let actual = self.bytes.borrow().as_deref().map(sha256);
        let matches = match expected {
            StoreExpectation::Missing => actual.is_none(),
            StoreExpectation::Digest(expected) => actual == Some(expected),
        };
        if !matches {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.compare-exchange",
                "memory store changed",
            ));
        }
        *self.bytes.borrow_mut() = Some(bytes.to_vec());
        Ok(())
    }

    fn set_aside(&self) -> Result<String, String> {
        let stored = self.bytes.borrow_mut().take();
        self.aside.borrow_mut().extend(stored);
        Ok("the kept copy".to_owned())
    }
}

fn edited(predecessor: &PersistedShortcutProfileLibrary) -> ShortcutProfileLibrary {
    let mut candidate = predecessor.library().clone();
    candidate
        .edit_active(|profile| {
            profile.policies_mut().set_chord_timeout(
                rspice_app_state::state::shortcuts::ChordTimeoutPolicy::ThreeSeconds,
            );
        })
        .unwrap();
    candidate
}

#[test]
fn a_library_is_written_one_way_and_read_however_it_is_laid_out() {
    let library = ShortcutProfileLibrary::default();
    let first = encode_store_bytes(&library, 1).unwrap();
    let second = encode_store_bytes(&library, 1).unwrap();
    assert_eq!(first, second);
    assert!(matches!(
        decode_store_bytes(&first),
        ShortcutProfileLibraryRestore::Compatible(_)
    ));
    // Laid out by hand, with the digest of an earlier version.
    let mut value: Value = serde_json::from_slice(&first).unwrap();
    value["payload-digest"] = Value::from("of an earlier version");
    let by_hand = serde_json::to_vec(&value).unwrap();
    let ShortcutProfileLibraryRestore::Compatible(read) = decode_store_bytes(&by_hand) else {
        panic!("a library laid out by hand was not read");
    };
    assert_eq!(read.library(), &library);
}

#[test]
fn create_is_create_only_and_update_requires_exact_predecessor() {
    let store = MemoryStore::default();
    let first = create_in_store(&store, &ShortcutProfileLibrary::default()).unwrap();
    assert!(create_in_store(&store, &ShortcutProfileLibrary::default()).is_err());
    let candidate = edited(&first);
    let second = update_in_store(&store, &first, &candidate).unwrap();
    assert_eq!(second.token().generation(), 2);
    assert!(update_in_store(&store, &first, &edited(&first)).is_err());
}

#[test]
fn late_external_edits_are_not_clobbered() {
    let store = MemoryStore::default();
    let first = create_in_store(&store, &ShortcutProfileLibrary::default()).unwrap();
    *store.bytes.borrow_mut() = Some(b"foreign late edit\n".to_vec());
    assert!(update_in_store(&store, &first, &edited(&first)).is_err());
    assert_eq!(
        store.bytes.borrow().as_deref(),
        Some(&b"foreign late edit\n"[..])
    );
}

/// A library that cannot be read is moved aside whole, and a new one is
/// started from the session's shortcuts, which can then be changed and saved.
#[test]
fn an_unreadable_library_is_kept_aside_and_a_new_one_takes_its_place() {
    let later = canonical_json_bytes(serde_json::json!({
        "format": SHORTCUT_LIBRARY_STORE_FORMAT,
        "schema-version": 99,
        "generation": 7,
        "library": {},
    }))
    .unwrap();
    for (stored, reason) in [
        (later, "another version of RSpice"),
        (b"{not-json".to_vec(), "JSON"),
    ] {
        let store = MemoryStore::default();
        *store.bytes.borrow_mut() = Some(stored.clone());
        let (startup, unreadable) =
            startup_from_store(&store, Some(&ShortcutProfileLibrary::default())).unwrap();
        let unreadable = unreadable.expect("the reader is told");
        assert!(unreadable.reason.contains(reason), "{}", unreadable.reason);
        assert_eq!(unreadable.kept, "the kept copy");
        assert_eq!(*store.aside.borrow(), [stored]);
        let ShortcutProfileLibraryStartup::Ready { persisted, .. } = startup else {
            panic!("no new library was started");
        };
        update_in_store(&store, &persisted, &edited(&persisted)).unwrap();
    }
}

#[test]
fn missing_store_may_initialize_once_from_compatible_session() {
    let store = MemoryStore::default();
    let (startup, unreadable) =
        startup_from_store(&store, Some(&ShortcutProfileLibrary::default())).unwrap();
    assert_eq!(unreadable, None);
    let ShortcutProfileLibraryStartup::Ready {
        persisted,
        initialized_from_session,
    } = startup
    else {
        panic!("compatible session was not initialized");
    };
    assert!(initialized_from_session);
    assert_eq!(persisted.token().generation(), 1);
}

#[test]
fn privacy_contract_rejects_project_paths_macros_and_credentials() {
    for field in [
        "project-id",
        "source-path",
        "recent-files",
        "macro-source",
        "credential-token",
        "access-token",
    ] {
        let mut value = serde_json::to_value(ShortcutProfileLibrary::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert(field.to_owned(), Value::String("private".to_owned()));
        assert!(
            validate_device_local_privacy(&value).is_err(),
            "accepted {field}"
        );
    }
    let allowed = serde_json::json!({
        "commands": {"open-project": {"bindings": []}},
        "protected-override-acknowledgements": ["save-project"]
    });
    validate_device_local_privacy(&allowed).unwrap();
}

#[test]
fn a_library_whose_revisions_have_run_out_is_not_read() {
    let mut value = serde_json::to_value(ShortcutProfileLibrary::default()).unwrap();
    value["revision"] = Value::from(u64::MAX);
    let bytes = canonical_json_bytes(serde_json::json!({
        "format": SHORTCUT_LIBRARY_STORE_FORMAT,
        "schema-version": SHORTCUT_LIBRARY_STORE_SCHEMA_VERSION,
        "generation": 9,
        "library": value,
    }))
    .unwrap();
    assert!(matches!(
        decode_store_bytes(&bytes),
        ShortcutProfileLibraryRestore::Unreadable(_)
    ));
}

#[test]
fn byte_limit_fails_before_store_mutation() {
    let store = MemoryStore::default();
    let oversized = "x".repeat(MAX_SHORTCUT_LIBRARY_STORE_BYTES);
    let library: ShortcutProfileLibrary = serde_json::from_value(serde_json::json!({
        "library-version": 1,
        "active": {"protected-override-acknowledgements": [oversized]},
        "named-presets": {},
        "revision": 0
    }))
    .unwrap();
    let error = create_in_store(&store, &library).unwrap_err();
    assert_eq!(error.code(), "shortcut-library.size-limit");
    assert!(store.bytes.borrow().is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_path_backend_round_trips_and_detects_cas_conflict() {
    let root = std::env::temp_dir().join(format!("rspice-shortcut-store-{}", uuid::Uuid::new_v4()));
    let store = NativeShortcutLibraryStore {
        path: root.join(NATIVE_FILENAME),
    };
    let first = create_in_store(&store, &ShortcutProfileLibrary::default()).unwrap();
    let restored = restore_from_store(&store).unwrap();
    assert!(matches!(
        restored,
        ShortcutProfileLibraryRestore::Compatible(_)
    ));
    std::fs::write(&store.path, b"late external edit\n").unwrap();
    assert!(update_in_store(&store, &first, &edited(&first)).is_err());
    assert_eq!(std::fs::read(&store.path).unwrap(), b"late external edit\n");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn browser_write_state_retains_completion_until_exact_token_poll() {
    let mut state = BrowserWriteLeaseState::default();
    let token = state.begin().unwrap();
    assert!(state.is_current(token));
    assert!(state.complete(token));
    assert!(!state.is_current(token));
    assert!(state.take_completed(token));
    assert!(!state.take_completed(token));
}

#[test]
fn browser_write_state_ignores_cancelled_and_stale_completions() {
    let mut state = BrowserWriteLeaseState::default();
    let cancelled = state.begin().unwrap();
    assert!(state.cancel(cancelled));
    let replacement = state.begin().unwrap();
    assert_ne!(cancelled, replacement);
    assert!(!state.complete(cancelled));
    assert!(state.is_current(replacement));
    assert!(state.complete(replacement));
    assert!(state.take_completed(replacement));
}

#[test]
fn browser_write_state_allows_only_one_owner_until_poll_or_cancel() {
    let mut state = BrowserWriteLeaseState::default();
    let first = state.begin().unwrap();
    assert_eq!(
        state.begin().unwrap_err().code(),
        "shortcut-library.browser-write-pending"
    );
    assert!(state.complete(first));
    assert_eq!(
        state.begin().unwrap_err().code(),
        "shortcut-library.browser-write-pending"
    );
    assert!(state.take_completed(first));
    assert!(state.begin().is_ok());
}

#[test]
fn verified_browser_commit_cannot_be_cancelled_before_cleanup_completes() {
    let mut state = BrowserWriteLeaseState::default();
    let cancellable = state.begin().unwrap();
    assert!(state.cancel(cancellable));

    let committed = state.begin().unwrap();
    assert!(state.mark_commit_verified(committed));
    assert!(!state.cancel(committed));
    assert!(state.complete(committed));
    assert!(!state.cancel(committed));
    assert!(state.take_completed(committed));
    assert!(state.begin().is_ok());
}

#[test]
fn verified_browser_commit_is_authoritative_even_if_lock_release_fails() {
    let release_error = ShortcutLibraryPersistenceError::new(
        "shortcut-library.browser-lock",
        "simulated release failure",
    );
    assert!(finish_verified_browser_commit(Ok(()), Err(release_error)).is_ok());

    let commit_error = ShortcutLibraryPersistenceError::new(
        "shortcut-library.browser-publish",
        "simulated commit failure",
    );
    assert_eq!(
        finish_verified_browser_commit(Err(commit_error.clone()), Ok(())).unwrap_err(),
        commit_error
    );
}

#[test]
fn commit_in_doubt_errors_are_typed_and_never_retryable_as_ordinary_failures() {
    let error = ShortcutLibraryPersistenceError::new(
        "shortcut-library.browser-commit-in-doubt",
        "simulated post-set verification failure",
    );
    assert!(error.is_commit_in_doubt());
    assert!(
        !ShortcutLibraryPersistenceError::new(
            "shortcut-library.browser-publish",
            "simulated pre-commit failure",
        )
        .is_commit_in_doubt()
    );
}
