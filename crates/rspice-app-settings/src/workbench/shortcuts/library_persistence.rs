//! Canonical, device-local persistence for the complete shortcut profile library.
//!
//! This store is intentionally independent from project/session persistence:
//! shortcut profiles follow the user across projects, while project paths,
//! recents, macros, credentials, and other workspace authority must never enter
//! these bytes. Publication is compare-and-swap so a stale preferences dialog,
//! import, rollback, process, or browser tab cannot clobber a newer edit.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::state::shortcuts::{ShortcutPreferences, ShortcutProfileLibrary};

pub const SHORTCUT_LIBRARY_STORE_FORMAT: &str = "rspice.shortcut-profile-library";
pub const SHORTCUT_LIBRARY_STORE_SCHEMA_VERSION: u16 = 1;
pub const MAX_SHORTCUT_LIBRARY_STORE_BYTES: usize = 4 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
pub const NATIVE_FILENAME: &str = "shortcut-profile-library.json";
#[cfg(target_arch = "wasm32")]
const BROWSER_STORAGE_KEY: &str = "rspice.shortcut-profile-library.canonical.v1";
#[cfg(target_arch = "wasm32")]
const BROWSER_LOCK_NAME: &str = "rspice-shortcut-profile-library-canonical-v1";
#[cfg(target_arch = "wasm32")]
const BROWSER_WRITE_TIMEOUT_MS: u32 = 15_000;

fn canonicalize_value(value: Value) -> Value {
    match value {
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(key, value)| (key, canonicalize_value(value)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.into_iter().map(canonicalize_value).collect()),
        scalar => scalar,
    }
}

/// `value` as pretty JSON with every object's keys sorted, and a final
/// newline: the same value always writes the same bytes.
pub fn canonical_json_bytes(value: Value) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = serde_json::to_vec_pretty(&canonicalize_value(value))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// `mine` with what `theirs` has of every field changed there and not here
/// since the two held `base`. A list is one field.
pub fn merged(base: Option<&Value>, mine: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
    if let (Some(Value::Object(mine)), Some(Value::Object(theirs))) = (mine, theirs) {
        let base = base.and_then(Value::as_object);
        let names = mine.keys().chain(theirs.keys());
        let fields = names.filter_map(|name| {
            let base = base.and_then(|base| base.get(name));
            merged(base, mine.get(name), theirs.get(name)).map(|field| (name.clone(), field))
        });
        return Some(Value::Object(fields.collect()));
    }
    if mine == base { theirs } else { mine }.cloned()
}

/// `edited`, which was `original` when the reader began, over `newer`, what
/// another window has saved since.
pub(crate) fn rebased(
    edited: &ShortcutPreferences,
    original: &ShortcutPreferences,
    newer: &ShortcutPreferences,
) -> Option<ShortcutPreferences> {
    let value = |profile| serde_json::to_value(profile).ok();
    let (edited, original, newer) = (value(edited)?, value(original)?, value(newer)?);
    serde_json::from_value(merged(Some(&original), Some(&edited), Some(&newer))?).ok()
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn hex_digest(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutLibraryPersistenceError {
    code: &'static str,
    message: String,
}

impl ShortcutLibraryPersistenceError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Another window saved a library since this one read it.
    pub(crate) fn changed_elsewhere() -> Self {
        Self::new(
            "shortcut-library.compare-exchange",
            "another RSpice window has changed the keyboard shortcuts in the meantime",
        )
    }

    pub(crate) fn is_changed_elsewhere(&self) -> bool {
        self.code == "shortcut-library.compare-exchange"
    }

    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    /// The failure text.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// A browser write crossed `localStorage.setItem` but could not prove the
    /// exact stored bytes afterwards. The caller must not restore stale CAS
    /// authority or attempt another write until storage is reloaded.
    #[must_use]
    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn is_commit_in_doubt(&self) -> bool {
        self.code == "shortcut-library.browser-commit-in-doubt"
    }
}

impl fmt::Display for ShortcutLibraryPersistenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ShortcutLibraryPersistenceError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutLibraryPersistenceToken {
    generation: u64,
    file_digest: [u8; 32],
}

impl ShortcutLibraryPersistenceToken {
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn generation(self) -> u64 {
        self.generation
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedShortcutProfileLibrary {
    library: ShortcutProfileLibrary,
    token: ShortcutLibraryPersistenceToken,
}

impl PersistedShortcutProfileLibrary {
    #[must_use]
    pub const fn library(&self) -> &ShortcutProfileLibrary {
        &self.library
    }

    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn token(&self) -> ShortcutLibraryPersistenceToken {
        self.token
    }

    /// Consume the durable result when the caller is ready to replace its live
    /// copy. This is the only library returned by a successful publication.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_snapshot(library: ShortcutProfileLibrary, generation: u64) -> Self {
        let file_digest = serde_json::to_vec(&library)
            .map(|bytes| sha256(&bytes))
            .unwrap_or([0; 32]);
        Self {
            library,
            token: ShortcutLibraryPersistenceToken {
                generation,
                file_digest,
            },
        }
    }
}

/// A stored library that could not be read, moved aside so that a new one
/// takes its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableShortcutLibrary {
    /// Why it could not be read.
    pub reason: String,
    /// Where it is kept.
    pub kept: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutProfileLibraryRestore {
    Missing,
    Compatible(Box<PersistedShortcutProfileLibrary>),
    /// Bytes that cannot be read, and why: another format or version, or
    /// damage. They are kept, and never written over.
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(test, feature = "test-support", not(target_arch = "wasm32")))]
pub enum ShortcutProfileLibraryStartup {
    Ready {
        persisted: Box<PersistedShortcutProfileLibrary>,
        initialized_from_session: bool,
    },
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreExpectation {
    Missing,
    Digest([u8; 32]),
}

struct PreparedStoreWrite {
    expected: StoreExpectation,
    bytes: Vec<u8>,
    persisted: PersistedShortcutProfileLibrary,
}

#[cfg(any(test, feature = "test-support", not(target_arch = "wasm32")))]
pub trait ShortcutLibraryStore {
    fn read(&self) -> Result<Option<Vec<u8>>, ShortcutLibraryPersistenceError>;
    fn compare_exchange(
        &self,
        expected: StoreExpectation,
        bytes: &[u8],
    ) -> Result<(), ShortcutLibraryPersistenceError>;

    /// Move what is stored out of the way, and say where it went.
    fn set_aside(&self) -> Result<String, String>;
}

/// Read a stored library. Its JSON may be laid out in any way, as a reader
/// who edits it by hand leaves it, and its keys may clash, as they do once a
/// later RSpice ships with a key the reader has set: the profile then says
/// which of them act.
pub fn decode_store_bytes(bytes: &[u8]) -> ShortcutProfileLibraryRestore {
    decode_library(bytes).map_or_else(ShortcutProfileLibraryRestore::Unreadable, |persisted| {
        ShortcutProfileLibraryRestore::Compatible(Box::new(persisted))
    })
}

fn decode_library(bytes: &[u8]) -> Result<PersistedShortcutProfileLibrary, String> {
    if bytes.len() > MAX_SHORTCUT_LIBRARY_STORE_BYTES {
        return Err(format!(
            "it is larger than {MAX_SHORTCUT_LIBRARY_STORE_BYTES} bytes"
        ));
    }
    let mut stored: Value =
        serde_json::from_slice(bytes).map_err(|error| format!("it is not valid JSON: {error}"))?;
    let text = |key: &str| stored.get(key).and_then(Value::as_str);
    let number = |key: &str| stored.get(key).and_then(Value::as_u64);
    if text("format") != Some(SHORTCUT_LIBRARY_STORE_FORMAT) {
        return Err("it does not hold keyboard shortcuts".to_owned());
    }
    match number("schema-version") {
        Some(version) if version == u64::from(SHORTCUT_LIBRARY_STORE_SCHEMA_VERSION) => {}
        Some(version) => {
            return Err(format!(
                "it was written by another version of RSpice (its format is version {version}, \
                 and this RSpice reads version {SHORTCUT_LIBRARY_STORE_SCHEMA_VERSION})"
            ));
        }
        None => return Err("it does not say which version of the format it is in".to_owned()),
    }
    let generation = number("generation").unwrap_or(0).max(1);
    let library = stored
        .get_mut("library")
        .map(Value::take)
        .ok_or("the shortcuts are missing from it")?;
    validate_device_local_privacy(&library)?;
    let library: ShortcutProfileLibrary =
        serde_json::from_value(library).map_err(|error| error.to_string())?;
    validate_library(&library)?;
    Ok(PersistedShortcutProfileLibrary {
        library,
        token: ShortcutLibraryPersistenceToken {
            generation,
            file_digest: sha256(bytes),
        },
    })
}

pub(crate) fn validate_library(library: &ShortcutProfileLibrary) -> Result<(), String> {
    if library.revision() == u64::MAX {
        return Err("shortcut profile library revision is exhausted".to_owned());
    }
    let value = serde_json::to_value(library)
        .map_err(|error| format!("shortcut profile library cannot be serialized: {error}"))?;
    validate_device_local_privacy(&value)
}

pub fn validate_device_local_privacy(value: &Value) -> Result<(), String> {
    fn walk(value: &Value, parent: Option<&str>, path: &mut Vec<String>) -> Result<(), String> {
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    let normalized = key
                        .chars()
                        .filter(|character| character.is_ascii_alphanumeric())
                        .flat_map(char::to_lowercase)
                        .collect::<String>();
                    let dynamic_command = parent == Some("commands");
                    let dynamic_preset = parent == Some("named-presets");
                    let protected_ack = key == "protected-override-acknowledgements";
                    let forbidden = [
                        "credential",
                        "password",
                        "secret",
                        "token",
                        "recent",
                        "path",
                        "project",
                        "macro",
                    ]
                    .iter()
                    .any(|term| normalized.contains(term));
                    if forbidden && !dynamic_command && !dynamic_preset && !protected_ack {
                        path.push(key.clone());
                        let rendered = path.join(".");
                        path.pop();
                        return Err(format!(
                            "shortcut library privacy contract rejects field '{rendered}'"
                        ));
                    }
                    if dynamic_command
                        && [
                            "credential",
                            "password",
                            "secret",
                            "token",
                            "recent",
                            "macro",
                        ]
                        .iter()
                        .any(|term| normalized.contains(term))
                    {
                        return Err(format!(
                            "shortcut library privacy contract rejects command entry '{key}'"
                        ));
                    }
                    path.push(key.clone());
                    walk(child, Some(key), path)?;
                    path.pop();
                }
                Ok(())
            }
            Value::Array(values) => {
                for (index, child) in values.iter().enumerate() {
                    path.push(index.to_string());
                    walk(child, parent, path)?;
                    path.pop();
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    walk(value, None, &mut Vec::new())
}

pub fn encode_store_bytes(
    library: &ShortcutProfileLibrary,
    generation: u64,
) -> Result<Vec<u8>, ShortcutLibraryPersistenceError> {
    if generation == 0 {
        return Err(ShortcutLibraryPersistenceError::new(
            "shortcut-library.invalid-generation",
            "generation zero is reserved for missing storage",
        ));
    }
    validate_library(library).map_err(|message| {
        ShortcutLibraryPersistenceError::new("shortcut-library.invalid-library", message)
    })?;
    let library_value = serde_json::to_value(library).map_err(|error| {
        ShortcutLibraryPersistenceError::new(
            "shortcut-library.serialize",
            format!("could not serialize shortcut profile library: {error}"),
        )
    })?;
    let bytes = canonical_json_bytes(serde_json::json!({
        "format": SHORTCUT_LIBRARY_STORE_FORMAT,
        "schema-version": SHORTCUT_LIBRARY_STORE_SCHEMA_VERSION,
        "generation": generation,
        "library": library_value,
    }))
    .map_err(|error| {
        ShortcutLibraryPersistenceError::new(
            "shortcut-library.serialize",
            format!("could not serialize shortcut library store: {error}"),
        )
    })?;
    if bytes.len() > MAX_SHORTCUT_LIBRARY_STORE_BYTES {
        return Err(ShortcutLibraryPersistenceError::new(
            "shortcut-library.size-limit",
            format!(
                "shortcut library store requires {} bytes; limit is {} bytes",
                bytes.len(),
                MAX_SHORTCUT_LIBRARY_STORE_BYTES
            ),
        ));
    }
    match decode_store_bytes(&bytes) {
        ShortcutProfileLibraryRestore::Compatible(decoded)
            if decoded.library == *library && decoded.token.generation == generation => {}
        _ => {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.self-validation",
                "the shortcut library failed its own check after it was written",
            ));
        }
    }
    Ok(bytes)
}

#[cfg(any(test, feature = "test-support", not(target_arch = "wasm32")))]
pub fn restore_from_store(
    store: &impl ShortcutLibraryStore,
) -> Result<ShortcutProfileLibraryRestore, ShortcutLibraryPersistenceError> {
    store.read().map(|bytes| {
        bytes
            .as_deref()
            .map_or(ShortcutProfileLibraryRestore::Missing, |bytes| {
                decode_store_bytes(bytes)
            })
    })
}

#[cfg(any(test, feature = "test-support", not(target_arch = "wasm32")))]
pub fn create_in_store(
    store: &impl ShortcutLibraryStore,
    library: &ShortcutProfileLibrary,
) -> Result<PersistedShortcutProfileLibrary, ShortcutLibraryPersistenceError> {
    let prepared = prepare_create(library)?;
    store.compare_exchange(prepared.expected, &prepared.bytes)?;
    Ok(prepared.persisted)
}

#[cfg(any(test, feature = "test-support", not(target_arch = "wasm32")))]
pub fn update_in_store(
    store: &impl ShortcutLibraryStore,
    predecessor: &PersistedShortcutProfileLibrary,
    candidate: &ShortcutProfileLibrary,
) -> Result<PersistedShortcutProfileLibrary, ShortcutLibraryPersistenceError> {
    let prepared = prepare_update(predecessor, candidate)?;
    store.compare_exchange(prepared.expected, &prepared.bytes)?;
    Ok(prepared.persisted)
}

fn prepare_create(
    library: &ShortcutProfileLibrary,
) -> Result<PreparedStoreWrite, ShortcutLibraryPersistenceError> {
    let bytes = encode_store_bytes(library, 1)?;
    let persisted = compatible_after_publication(&bytes)?;
    Ok(PreparedStoreWrite {
        expected: StoreExpectation::Missing,
        bytes,
        persisted,
    })
}

fn prepare_update(
    predecessor: &PersistedShortcutProfileLibrary,
    candidate: &ShortcutProfileLibrary,
) -> Result<PreparedStoreWrite, ShortcutLibraryPersistenceError> {
    if candidate.revision() <= predecessor.library.revision() {
        return Err(ShortcutLibraryPersistenceError::new(
            "shortcut-library.stale-revision",
            format!(
                "candidate revision {} must be newer than predecessor revision {}",
                candidate.revision(),
                predecessor.library.revision()
            ),
        ));
    }
    let generation = predecessor.token.generation.checked_add(1).ok_or_else(|| {
        ShortcutLibraryPersistenceError::new(
            "shortcut-library.generation-exhausted",
            "shortcut library persistence generation is exhausted",
        )
    })?;
    let bytes = encode_store_bytes(candidate, generation)?;
    let persisted = compatible_after_publication(&bytes)?;
    Ok(PreparedStoreWrite {
        expected: StoreExpectation::Digest(predecessor.token.file_digest),
        bytes,
        persisted,
    })
}

fn compatible_after_publication(
    bytes: &[u8],
) -> Result<PersistedShortcutProfileLibrary, ShortcutLibraryPersistenceError> {
    match decode_store_bytes(bytes) {
        ShortcutProfileLibraryRestore::Compatible(persisted) => Ok(*persisted),
        _ => Err(ShortcutLibraryPersistenceError::new(
            "shortcut-library.self-validation",
            "the saved shortcut library could not be read back",
        )),
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
thread_local! {
    static TEST_FILE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Keep the shortcuts of every application this thread starts in `path`, not
/// in the settings folder.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
pub fn keep_shortcuts_in(path: std::path::PathBuf) {
    TEST_FILE.set(Some(path));
}

/// The library the store holds now, when another window has saved one since
/// `known` was read.
pub(crate) fn newer_library(
    known: &PersistedShortcutProfileLibrary,
) -> Option<PersistedShortcutProfileLibrary> {
    #[cfg(not(target_arch = "wasm32"))]
    let restored = restore_from_store(&NativeShortcutLibraryStore::production().ok()?).ok()?;
    #[cfg(target_arch = "wasm32")]
    let restored = restore_shortcut_profile_library_browser().ok()?;
    match restored {
        ShortcutProfileLibraryRestore::Compatible(newer) if newer.token != known.token => {
            Some(*newer)
        }
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct NativeShortcutLibraryStore {
    pub path: std::path::PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl NativeShortcutLibraryStore {
    fn production() -> Result<Self, ShortcutLibraryPersistenceError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(path) = TEST_FILE.with_borrow(Clone::clone) {
            return Ok(Self { path });
        }
        let root = dirs::config_dir()
            .or_else(dirs::data_local_dir)
            .ok_or_else(|| {
                ShortcutLibraryPersistenceError::new(
                    "shortcut-library.config-directory",
                    "operating system did not provide a user configuration or local data directory",
                )
            })?;
        Ok(Self {
            path: root.join("RSpice").join(NATIVE_FILENAME),
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ShortcutLibraryStore for NativeShortcutLibraryStore {
    fn read(&self) -> Result<Option<Vec<u8>>, ShortcutLibraryPersistenceError> {
        crate::io::durable_file::reconcile_publication(&self.path).map_err(|error| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.reconcile",
                format!("could not reconcile '{}': {error}", self.path.display()),
            )
        })?;
        let metadata = match std::fs::metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(ShortcutLibraryPersistenceError::new(
                    "shortcut-library.read",
                    format!("could not inspect '{}': {error}", self.path.display()),
                ));
            }
        };
        if !metadata.is_file() {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.read",
                format!("'{}' is not a regular file", self.path.display()),
            ));
        }
        if metadata.len() > MAX_SHORTCUT_LIBRARY_STORE_BYTES as u64 {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.size-limit",
                format!(
                    "'{}' exceeds the {} byte limit",
                    self.path.display(),
                    MAX_SHORTCUT_LIBRARY_STORE_BYTES
                ),
            ));
        }
        let bytes = std::fs::read(&self.path).map_err(|error| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.read",
                format!("could not read '{}': {error}", self.path.display()),
            )
        })?;
        if bytes.len() > MAX_SHORTCUT_LIBRARY_STORE_BYTES {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.size-limit",
                format!(
                    "'{}' grew beyond the {} byte limit while being read",
                    self.path.display(),
                    MAX_SHORTCUT_LIBRARY_STORE_BYTES
                ),
            ));
        }
        Ok(Some(bytes))
    }

    fn compare_exchange(
        &self,
        expected: StoreExpectation,
        bytes: &[u8],
    ) -> Result<(), ShortcutLibraryPersistenceError> {
        let expected = match expected {
            StoreExpectation::Missing => crate::io::durable_file::ExpectedContent::Missing,
            StoreExpectation::Digest(digest) => {
                crate::io::durable_file::ExpectedContent::Digest(digest)
            }
        };
        crate::io::durable_file::compare_exchange_bytes(&self.path, expected, bytes).map_err(
            |error| match error {
                crate::io::durable_file::CompareExchangeError::Conflict { .. } => {
                    ShortcutLibraryPersistenceError::changed_elsewhere()
                }
                error => ShortcutLibraryPersistenceError::new(
                    "shortcut-library.publish",
                    format!("could not publish '{}': {error}", self.path.display()),
                ),
            },
        )
    }

    fn set_aside(&self) -> Result<String, String> {
        rspice_app_services::services::open_windows::set_aside(&self.path)
            .map(|kept| kept.display().to_string())
            .map_err(|error| error.to_string())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn update_shortcut_profile_library_native(
    predecessor: &PersistedShortcutProfileLibrary,
    candidate: &ShortcutProfileLibrary,
) -> Result<PersistedShortcutProfileLibrary, ShortcutLibraryPersistenceError> {
    update_in_store(
        &NativeShortcutLibraryStore::production()?,
        predecessor,
        candidate,
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub fn startup_shortcut_profile_library_native(
    compatible_session_library: Option<&ShortcutProfileLibrary>,
) -> Result<
    (
        ShortcutProfileLibraryStartup,
        Option<UnreadableShortcutLibrary>,
    ),
    ShortcutLibraryPersistenceError,
> {
    let store = NativeShortcutLibraryStore::production()?;
    startup_from_store(&store, compatible_session_library)
}

#[cfg(any(test, feature = "test-support", not(target_arch = "wasm32")))]
pub fn startup_from_store(
    store: &impl ShortcutLibraryStore,
    compatible_session_library: Option<&ShortcutProfileLibrary>,
) -> Result<
    (
        ShortcutProfileLibraryStartup,
        Option<UnreadableShortcutLibrary>,
    ),
    ShortcutLibraryPersistenceError,
> {
    let (restored, unreadable) =
        without_unreadable(restore_from_store(store)?, || store.set_aside())?;
    let startup = match restored {
        Some(persisted) => ShortcutProfileLibraryStartup::Ready {
            persisted,
            initialized_from_session: false,
        },
        None => {
            if let Some(library) = compatible_session_library {
                ShortcutProfileLibraryStartup::Ready {
                    persisted: Box::new(create_in_store(store, library)?),
                    initialized_from_session: true,
                }
            } else {
                ShortcutProfileLibraryStartup::Missing
            }
        }
    };
    Ok((startup, unreadable))
}

/// `restored`, an unreadable library moved aside and reported instead, so
/// that the store is then as empty as a new one.
fn without_unreadable(
    restored: ShortcutProfileLibraryRestore,
    set_aside: impl FnOnce() -> Result<String, String>,
) -> Result<
    (
        Option<Box<PersistedShortcutProfileLibrary>>,
        Option<UnreadableShortcutLibrary>,
    ),
    ShortcutLibraryPersistenceError,
> {
    match restored {
        ShortcutProfileLibraryRestore::Missing => Ok((None, None)),
        ShortcutProfileLibraryRestore::Compatible(persisted) => Ok((Some(persisted), None)),
        ShortcutProfileLibraryRestore::Unreadable(reason) => match set_aside() {
            Ok(kept) => Ok((None, Some(UnreadableShortcutLibrary { reason, kept }))),
            Err(error) => Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.set-aside",
                format!("{reason}. It could not be moved aside either: {error}"),
            )),
        },
    }
}

#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserShortcutLibraryWriteToken(u64);

#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
#[derive(Debug, Default)]
pub struct BrowserWriteLeaseState {
    next_generation: u64,
    active: Option<BrowserShortcutLibraryWriteToken>,
    commit_verified: bool,
    completed: bool,
}

#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
impl BrowserWriteLeaseState {
    pub fn begin(
        &mut self,
    ) -> Result<BrowserShortcutLibraryWriteToken, ShortcutLibraryPersistenceError> {
        if self.active.is_some() {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-write-pending",
                "a shortcut library browser write is already pending or awaiting acknowledgement",
            ));
        }
        self.next_generation = self.next_generation.checked_add(1).ok_or_else(|| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-token-exhausted",
                "browser shortcut library operation tokens are exhausted",
            )
        })?;
        let token = BrowserShortcutLibraryWriteToken(self.next_generation);
        self.active = Some(token);
        self.commit_verified = false;
        self.completed = false;
        Ok(token)
    }

    pub fn is_current(&self, token: BrowserShortcutLibraryWriteToken) -> bool {
        self.active == Some(token) && !self.completed
    }

    pub fn complete(&mut self, token: BrowserShortcutLibraryWriteToken) -> bool {
        if !self.is_current(token) {
            return false;
        }
        self.completed = true;
        true
    }

    /// Cross the irreversible publication boundary after an exact storage
    /// reread. From this point cancellation must fail and the owner must poll
    /// the eventual completion, even while Web Lock cleanup is still pending.
    pub fn mark_commit_verified(&mut self, token: BrowserShortcutLibraryWriteToken) -> bool {
        if !self.is_current(token) {
            return false;
        }
        self.commit_verified = true;
        true
    }

    pub fn take_completed(&mut self, token: BrowserShortcutLibraryWriteToken) -> bool {
        if self.active != Some(token) || !self.completed {
            return false;
        }
        self.active = None;
        self.commit_verified = false;
        self.completed = false;
        true
    }

    pub fn cancel(&mut self, token: BrowserShortcutLibraryWriteToken) -> bool {
        if self.active != Some(token) || self.commit_verified || self.completed {
            return false;
        }
        self.active = None;
        self.commit_verified = false;
        self.completed = false;
        true
    }
}

#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
pub fn finish_verified_browser_commit(
    commit: Result<(), ShortcutLibraryPersistenceError>,
    release: Result<(), ShortcutLibraryPersistenceError>,
) -> Result<(), ShortcutLibraryPersistenceError> {
    match commit {
        Ok(()) => {
            if let Err(error) = release {
                // Exact localStorage reread is the durable commit boundary.
                // A lock-manager cleanup error cannot truthfully reverse it.
                log::warn!(
                    "verified shortcut library commit succeeded, but Web Lock release reported: {error}"
                );
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
struct BrowserWriteOwner {
    lease: BrowserWriteLeaseState,
    completion: Option<Result<PersistedShortcutProfileLibrary, ShortcutLibraryPersistenceError>>,
    repaint: Option<egui::Context>,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_WRITE_OWNER: std::cell::RefCell<BrowserWriteOwner> =
        std::cell::RefCell::new(BrowserWriteOwner::default());
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserShortcutProfileLibraryStartup {
    Ready(Box<PersistedShortcutProfileLibrary>),
    InitializationStarted(BrowserShortcutLibraryWriteToken),
    Missing,
}

/// Synchronously reads one complete localStorage value. The returned bytes are
/// an atomic browser storage observation; no eframe storage mirror is involved.
#[cfg(target_arch = "wasm32")]
pub fn restore_shortcut_profile_library_browser()
-> Result<ShortcutProfileLibraryRestore, ShortcutLibraryPersistenceError> {
    Ok(browser_storage_bytes()?
        .as_deref()
        .map_or(ShortcutProfileLibraryRestore::Missing, decode_store_bytes))
}

/// Keep what the browser stores under a name of its own, so that a new
/// library takes its place, and say where it went.
#[cfg(target_arch = "wasm32")]
fn set_browser_library_aside() -> Result<String, String> {
    let storage = browser_storage().map_err(|error| error.message().to_owned())?;
    let refused = |error| format!("the browser refused the change ({})", js_error(error));
    let backup = format!(
        "{BROWSER_STORAGE_KEY}.bad-{}",
        crate::time_compat::unix_epoch().as_secs()
    );
    if let Some(stored) = storage.get_item(BROWSER_STORAGE_KEY).map_err(refused)? {
        storage.set_item(&backup, &stored).map_err(refused)?;
        storage.remove_item(BROWSER_STORAGE_KEY).map_err(refused)?;
    }
    Ok(format!("browser storage key '{backup}'"))
}

#[cfg(target_arch = "wasm32")]
pub fn start_create_shortcut_profile_library_browser(
    library: &ShortcutProfileLibrary,
    repaint: &egui::Context,
) -> Result<BrowserShortcutLibraryWriteToken, ShortcutLibraryPersistenceError> {
    start_browser_write(prepare_create(library)?, repaint)
}

#[cfg(target_arch = "wasm32")]
pub fn start_update_shortcut_profile_library_browser(
    predecessor: &PersistedShortcutProfileLibrary,
    candidate: &ShortcutProfileLibrary,
    repaint: &egui::Context,
) -> Result<BrowserShortcutLibraryWriteToken, ShortcutLibraryPersistenceError> {
    start_browser_write(prepare_update(predecessor, candidate)?, repaint)
}

#[cfg(target_arch = "wasm32")]
pub fn poll_shortcut_profile_library_browser_write(
    token: BrowserShortcutLibraryWriteToken,
) -> Option<Result<PersistedShortcutProfileLibrary, ShortcutLibraryPersistenceError>> {
    BROWSER_WRITE_OWNER.with(|owner| {
        let mut owner = owner.borrow_mut();
        if !owner.lease.take_completed(token) {
            return None;
        }
        owner.repaint = None;
        owner.completion.take()
    })
}

/// Cancels an operation before its synchronous localStorage commit point.
/// A late task checks the generation again while holding the Web Lock and is
/// therefore unable to publish or complete over a replacement operation.
#[cfg(target_arch = "wasm32")]
pub fn cancel_shortcut_profile_library_browser_write(
    token: BrowserShortcutLibraryWriteToken,
) -> bool {
    BROWSER_WRITE_OWNER.with(|owner| {
        let mut owner = owner.borrow_mut();
        let cancelled = owner.lease.cancel(token);
        if cancelled {
            owner.completion = None;
            if let Some(repaint) = owner.repaint.take() {
                repaint.request_repaint();
            }
        }
        cancelled
    })
}

#[cfg(target_arch = "wasm32")]
pub fn startup_shortcut_profile_library_browser(
    compatible_session_library: Option<&ShortcutProfileLibrary>,
    repaint: &egui::Context,
) -> Result<
    (
        BrowserShortcutProfileLibraryStartup,
        Option<UnreadableShortcutLibrary>,
    ),
    ShortcutLibraryPersistenceError,
> {
    let (restored, unreadable) = without_unreadable(
        restore_shortcut_profile_library_browser()?,
        set_browser_library_aside,
    )?;
    let startup = match restored {
        Some(persisted) => BrowserShortcutProfileLibraryStartup::Ready(persisted),
        None => {
            if let Some(library) = compatible_session_library {
                BrowserShortcutProfileLibraryStartup::InitializationStarted(
                    start_create_shortcut_profile_library_browser(library, repaint)?,
                )
            } else {
                BrowserShortcutProfileLibraryStartup::Missing
            }
        }
    };
    Ok((startup, unreadable))
}

#[cfg(target_arch = "wasm32")]
fn start_browser_write(
    prepared: PreparedStoreWrite,
    repaint: &egui::Context,
) -> Result<BrowserShortcutLibraryWriteToken, ShortcutLibraryPersistenceError> {
    let token = BROWSER_WRITE_OWNER.with(|owner| {
        let mut owner = owner.borrow_mut();
        let token = owner.lease.begin()?;
        owner.completion = None;
        owner.repaint = Some(repaint.clone());
        Ok(token)
    })?;
    wasm_bindgen_futures::spawn_local(async move {
        let result = browser_compare_exchange(token, prepared.expected, &prepared.bytes)
            .await
            .map(|()| prepared.persisted);
        finish_browser_write(token, result);
    });
    Ok(token)
}

#[cfg(target_arch = "wasm32")]
fn browser_operation_is_current(token: BrowserShortcutLibraryWriteToken) -> bool {
    BROWSER_WRITE_OWNER.with(|owner| owner.borrow().lease.is_current(token))
}

#[cfg(target_arch = "wasm32")]
fn mark_browser_commit_verified(token: BrowserShortcutLibraryWriteToken) -> bool {
    BROWSER_WRITE_OWNER.with(|owner| owner.borrow_mut().lease.mark_commit_verified(token))
}

#[cfg(target_arch = "wasm32")]
fn finish_browser_write(
    token: BrowserShortcutLibraryWriteToken,
    result: Result<PersistedShortcutProfileLibrary, ShortcutLibraryPersistenceError>,
) {
    let repaint = BROWSER_WRITE_OWNER.with(|owner| {
        let mut owner = owner.borrow_mut();
        if !owner.lease.complete(token) {
            return None;
        }
        owner.completion = Some(result);
        owner.repaint.clone()
    });
    if let Some(repaint) = repaint {
        repaint.request_repaint();
    }
}

#[cfg(target_arch = "wasm32")]
fn browser_storage() -> Result<web_sys::Storage, ShortcutLibraryPersistenceError> {
    web_sys::window()
        .ok_or_else(|| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-storage",
                "browser window is unavailable",
            )
        })?
        .local_storage()
        .map_err(|error| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-storage",
                format!("localStorage access was rejected: {}", js_error(error)),
            )
        })?
        .ok_or_else(|| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-storage",
                "localStorage is unavailable",
            )
        })
}

#[cfg(target_arch = "wasm32")]
fn browser_storage_bytes() -> Result<Option<Vec<u8>>, ShortcutLibraryPersistenceError> {
    let value = browser_storage()?
        .get_item(BROWSER_STORAGE_KEY)
        .map_err(|error| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-read",
                format!("localStorage read was rejected: {}", js_error(error)),
            )
        })?;
    let Some(value) = value else {
        return Ok(None);
    };
    if value.len() > MAX_SHORTCUT_LIBRARY_STORE_BYTES {
        return Err(ShortcutLibraryPersistenceError::new(
            "shortcut-library.size-limit",
            format!(
                "browser shortcut library store exceeds the {} byte limit",
                MAX_SHORTCUT_LIBRARY_STORE_BYTES
            ),
        ));
    }
    Ok(Some(value.into_bytes()))
}

#[cfg(target_arch = "wasm32")]
async fn browser_compare_exchange(
    token: BrowserShortcutLibraryWriteToken,
    expected: StoreExpectation,
    bytes: &[u8],
) -> Result<(), ShortcutLibraryPersistenceError> {
    let lock = acquire_shortcut_library_web_lock().await?;
    let result = (|| {
        if !browser_operation_is_current(token) {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-cancelled",
                "browser shortcut library write was cancelled before publication",
            ));
        }
        let storage = browser_storage()?;
        let current = storage.get_item(BROWSER_STORAGE_KEY).map_err(|error| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-read",
                format!("localStorage CAS read was rejected: {}", js_error(error)),
            )
        })?;
        let current_digest = current.as_deref().map(str::as_bytes).map(sha256);
        let matches = match expected {
            StoreExpectation::Missing => current.is_none(),
            StoreExpectation::Digest(digest) => current_digest == Some(digest),
        };
        if !matches {
            return Err(ShortcutLibraryPersistenceError::changed_elsewhere());
        }
        // No await is permitted from this generation check through setItem:
        // cancellation and another task cannot interleave at the commit point.
        if !browser_operation_is_current(token) {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-cancelled",
                "browser shortcut library write was cancelled before publication",
            ));
        }
        let text = std::str::from_utf8(bytes).map_err(|error| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.serialize",
                format!("the shortcut library being saved is not valid UTF-8: {error}"),
            )
        })?;
        storage
            .set_item(BROWSER_STORAGE_KEY, text)
            .map_err(|error| {
                ShortcutLibraryPersistenceError::new(
                    "shortcut-library.browser-publish",
                    format!(
                        "localStorage publication was rejected (quota/security): {}",
                        js_error(error)
                    ),
                )
            })?;
        // setItem has returned successfully. This is now non-cancellable even
        // if the exact verification read fails and the commit must be reported
        // as in-doubt rather than falsely restoring predecessor authority.
        if !mark_browser_commit_verified(token) {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-commit-in-doubt",
                "shortcut library bytes were stored, but publication ownership was lost before verification",
            ));
        }
        let verified = storage.get_item(BROWSER_STORAGE_KEY).map_err(|error| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-commit-in-doubt",
                format!(
                    "the shortcut library was stored, but reading it back to verify failed: {}",
                    js_error(error)
                ),
            )
        })?;
        if verified.as_deref().map(str::as_bytes) != Some(bytes) {
            return Err(ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-commit-in-doubt",
                "the shortcut library was stored, but reading it back did not match what was written",
            ));
        }
        Ok(())
    })();
    let release = release_shortcut_library_web_lock(lock).await;
    finish_verified_browser_commit(result, release)
}

#[cfg(target_arch = "wasm32")]
struct ShortcutLibraryWebLock {
    release: js_sys::Function,
    request: js_sys::Promise,
    _callback:
        wasm_bindgen::closure::Closure<dyn FnMut(wasm_bindgen::JsValue) -> wasm_bindgen::JsValue>,
}

#[cfg(target_arch = "wasm32")]
async fn acquire_shortcut_library_web_lock()
-> Result<ShortcutLibraryWebLock, ShortcutLibraryPersistenceError> {
    use wasm_bindgen::JsCast as _;

    let window = web_sys::window().ok_or_else(|| {
        ShortcutLibraryPersistenceError::new(
            "shortcut-library.browser-lock",
            "browser window is unavailable",
        )
    })?;
    let navigator = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("navigator"))
        .map_err(|error| browser_lock_error("could not inspect browser navigator", error))?;
    let locks = js_sys::Reflect::get(&navigator, &wasm_bindgen::JsValue::from_str("locks"))
        .map_err(|error| browser_lock_error("could not inspect Web Locks", error))?;
    let request_method = js_sys::Reflect::get(&locks, &wasm_bindgen::JsValue::from_str("request"))
        .map_err(|error| browser_lock_error("could not inspect Web Locks request", error))?;
    if !request_method.is_function() {
        return Err(ShortcutLibraryPersistenceError::new(
            "shortcut-library.browser-lock",
            "Web Locks API is unavailable; cross-tab publication fails closed",
        ));
    }

    let mut release_resolver = None;
    let release_promise = js_sys::Promise::new(&mut |resolve, _reject| {
        release_resolver = Some(resolve.clone());
    });
    let release = release_resolver.ok_or_else(|| {
        ShortcutLibraryPersistenceError::new(
            "shortcut-library.browser-lock",
            "could not initialize Web Lock release",
        )
    })?;
    let acquired_resolver = std::rc::Rc::new(std::cell::RefCell::new(None));
    let acquired_resolver_for_promise = acquired_resolver.clone();
    let acquired_promise = js_sys::Promise::new(&mut move |resolve, _reject| {
        *acquired_resolver_for_promise.borrow_mut() = Some(resolve.clone());
    });
    let callback_resolver = acquired_resolver;
    let callback_release = release_promise.clone();
    let callback = wasm_bindgen::closure::Closure::<
        dyn FnMut(wasm_bindgen::JsValue) -> wasm_bindgen::JsValue,
    >::new(move |lock: wasm_bindgen::JsValue| {
        let acquired = !lock.is_null() && !lock.is_undefined();
        if let Some(resolve) = callback_resolver.borrow_mut().take() {
            let _ = resolve.call1(
                &wasm_bindgen::JsValue::UNDEFINED,
                &wasm_bindgen::JsValue::from_bool(acquired),
            );
        }
        if acquired {
            callback_release.clone().into()
        } else {
            wasm_bindgen::JsValue::UNDEFINED
        }
    });
    let options = js_sys::Object::new();
    set_js_field(
        &options,
        "mode",
        &wasm_bindgen::JsValue::from_str("exclusive"),
    )?;
    set_js_field(
        &options,
        "ifAvailable",
        &wasm_bindgen::JsValue::from_bool(true),
    )?;
    let request = call_js_method(
        &locks,
        "request",
        &[
            wasm_bindgen::JsValue::from_str(BROWSER_LOCK_NAME),
            options.into(),
            callback.as_ref().clone(),
        ],
    )?
    .dyn_into::<js_sys::Promise>()
    .map_err(|_| {
        ShortcutLibraryPersistenceError::new(
            "shortcut-library.browser-lock",
            "Web Locks request did not return a Promise",
        )
    })?;
    let acquired = match await_browser_promise(acquired_promise, "Web Lock acquisition").await {
        Ok(value) => value.as_bool().unwrap_or(false),
        Err(error) => {
            let _ = release.call0(&wasm_bindgen::JsValue::UNDEFINED);
            callback.forget();
            return Err(error);
        }
    };
    if !acquired {
        let _ = await_browser_promise(request, "unavailable Web Lock cleanup").await;
        return Err(ShortcutLibraryPersistenceError::new(
            "shortcut-library.browser-lock-busy",
            "shortcut library is being saved in another RSpice tab",
        ));
    }
    Ok(ShortcutLibraryWebLock {
        release,
        request,
        _callback: callback,
    })
}

#[cfg(target_arch = "wasm32")]
async fn release_shortcut_library_web_lock(
    lock: ShortcutLibraryWebLock,
) -> Result<(), ShortcutLibraryPersistenceError> {
    lock.release
        .call0(&wasm_bindgen::JsValue::UNDEFINED)
        .map_err(|error| {
            browser_lock_error("could not release shortcut library Web Lock", error)
        })?;
    await_browser_promise(lock.request, "Web Lock release")
        .await
        .map(|_| ())
}

#[cfg(target_arch = "wasm32")]
async fn await_browser_promise(
    promise: js_sys::Promise,
    operation: &str,
) -> Result<wasm_bindgen::JsValue, ShortcutLibraryPersistenceError> {
    let race = js_sys::Array::new();
    race.push(&promise);
    race.push(&browser_timeout_promise(operation));
    wasm_bindgen_futures::JsFuture::from(js_sys::Promise::race(&race))
        .await
        .map_err(|error| browser_lock_error(operation, error))
}

#[cfg(target_arch = "wasm32")]
fn browser_timeout_promise(operation: &str) -> js_sys::Promise {
    let message = format!(
        "{operation} timed out after {} seconds",
        BROWSER_WRITE_TIMEOUT_MS / 1_000
    );
    js_sys::Promise::new(&mut move |_resolve, reject| {
        let timeout_reject = reject.clone();
        let timeout_message = message.clone();
        let callback = wasm_bindgen::closure::Closure::once_into_js(move || {
            let _ = timeout_reject.call1(
                &wasm_bindgen::JsValue::UNDEFINED,
                &wasm_bindgen::JsValue::from_str(&timeout_message),
            );
        });
        let Some(window) = web_sys::window() else {
            let _ = reject.call1(
                &wasm_bindgen::JsValue::UNDEFINED,
                &wasm_bindgen::JsValue::from_str("browser window is unavailable"),
            );
            return;
        };
        if let Err(error) = call_js_method(
            &window.into(),
            "setTimeout",
            &[
                callback,
                wasm_bindgen::JsValue::from_f64(BROWSER_WRITE_TIMEOUT_MS as f64),
            ],
        ) {
            let _ = reject.call1(
                &wasm_bindgen::JsValue::UNDEFINED,
                &wasm_bindgen::JsValue::from_str(error.message()),
            );
        }
    })
}

#[cfg(target_arch = "wasm32")]
fn call_js_method(
    receiver: &wasm_bindgen::JsValue,
    name: &str,
    arguments: &[wasm_bindgen::JsValue],
) -> Result<wasm_bindgen::JsValue, ShortcutLibraryPersistenceError> {
    use wasm_bindgen::JsCast as _;

    let function = js_sys::Reflect::get(receiver, &wasm_bindgen::JsValue::from_str(name))
        .map_err(|error| browser_lock_error(&format!("could not inspect {name}"), error))?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| {
            ShortcutLibraryPersistenceError::new(
                "shortcut-library.browser-api",
                format!("browser object has no callable {name} method"),
            )
        })?;
    let args = js_sys::Array::new();
    for argument in arguments {
        args.push(argument);
    }
    function
        .apply(receiver, &args)
        .map_err(|error| browser_lock_error(&format!("browser {name} call failed"), error))
}

#[cfg(target_arch = "wasm32")]
fn set_js_field(
    object: &js_sys::Object,
    name: &str,
    value: &wasm_bindgen::JsValue,
) -> Result<(), ShortcutLibraryPersistenceError> {
    js_sys::Reflect::set(object, &wasm_bindgen::JsValue::from_str(name), value)
        .map(|_| ())
        .map_err(|error| browser_lock_error(&format!("could not set Web Lock {name}"), error))
}

#[cfg(target_arch = "wasm32")]
fn browser_lock_error(
    operation: &str,
    error: wasm_bindgen::JsValue,
) -> ShortcutLibraryPersistenceError {
    ShortcutLibraryPersistenceError::new(
        "shortcut-library.browser-lock",
        format!("{operation}: {}", js_error(error)),
    )
}

#[cfg(target_arch = "wasm32")]
fn js_error(value: wasm_bindgen::JsValue) -> String {
    js_sys::Reflect::get(&value, &wasm_bindgen::JsValue::from_str("message"))
        .ok()
        .and_then(|message| message.as_string())
        .or_else(|| value.as_string())
        .unwrap_or_else(|| "the browser reported an error without a message".to_owned())
}
