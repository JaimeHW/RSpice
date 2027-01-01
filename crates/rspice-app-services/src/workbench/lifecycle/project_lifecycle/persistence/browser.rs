//! Browser persistence: File System Access handles and their bindings.
//!
//! A browser binding is only usable while the page still holds a live handle
//! with granted permission, so every operation re-proves ownership and
//! permission before it writes — a stored record is never trusted on its own.
//! Permission prompts and picker cancellation are distinguished from real
//! failures, because a user declining is not an error to report as one.

// Every item below is browser-only, so on native there is nothing here to
// need the parent's names.
#[cfg(target_arch = "wasm32")]
use super::*;
#[cfg(target_arch = "wasm32")]
use rspice_app_state::browser_store::{self, PROJECT_BINDINGS};

#[cfg(target_arch = "wasm32")]
pub(crate) fn start_browser_binding_persist(
    binding: PersistenceBinding,
    complete: impl FnOnce(Result<(), String>) + 'static,
) {
    let PersistenceBinding::Browser { handle_id, binding } = binding;
    let BrowserBinding {
        receipt,
        display_name,
        persisted_generation,
    } = binding;
    let BrowserBindingReceipt {
        binding_id,
        backend,
        project_id,
        accepted_generation,
        accepted_digest,
    } = receipt;
    let handle = match resolve_browser_handle(handle_id) {
        Ok(handle) => handle,
        Err(error) => {
            complete(Err(error));
            return;
        }
    };
    wasm_bindgen_futures::spawn_local(async move {
        let lock = match acquire_browser_web_lock(binding_id, true).await {
            Ok(lock) => lock,
            Err(error) => {
                complete(Err(error));
                return;
            }
        };
        let result = persist_browser_binding(BrowserBindingPersistRequest {
            binding_id,
            backend,
            project_id: &project_id,
            accepted_generation,
            expected_generation: persisted_generation,
            handle: &handle,
            digest: accepted_digest,
            display_name: &display_name,
        })
        .await;
        let release = release_browser_web_lock(lock).await;
        if let Err(error) = &release {
            log::warn!("browser binding lock release reported an error after CAS: {error}");
        }
        complete(result);
    });
}

#[cfg(target_arch = "wasm32")]
pub(super) enum BrowserWriteStart {
    Existing {
        handle: wasm_bindgen::JsValue,
        target: BrowserWriteTarget,
    },
    Picker {
        picker: js_sys::Promise,
        target: BrowserWriteTarget,
    },
    Opfs {
        target: BrowserWriteTarget,
    },
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn run_browser_write<P>(
    operation: BrowserWriteStart,
    suggested_name: &str,
    persist_binding: bool,
    payload: &mut P,
    bytes_for: impl FnOnce(&mut P, Option<&str>) -> Result<Vec<u8>, String>,
) -> BrowserWriteResult {
    let prepared = match operation {
        BrowserWriteStart::Existing { handle, target } => (handle, target, false, None),
        BrowserWriteStart::Picker { picker, target } => {
            let handle = match wasm_bindgen_futures::JsFuture::from(picker).await {
                Ok(handle) => handle,
                Err(error) if js_error_name(&error) == Some("AbortError") => {
                    return BrowserWriteResult::Cancelled;
                }
                Err(error) => return BrowserWriteResult::Failed(js_error(error).into()),
            };
            if let Err(error) = validate_browser_write_handle(&handle, true) {
                return BrowserWriteResult::Failed(error.into());
            }
            let picked = js_sys::Reflect::get(&handle, &wasm_bindgen::JsValue::from_str("name"))
                .ok()
                .and_then(|name| name.as_string());
            let handle_id = register_browser_handle(handle.clone());
            let mut target = target;
            target.handle_id = Some(handle_id);
            (handle, target, true, picked)
        }
        BrowserWriteStart::Opfs { target } => {
            let handle = match open_opfs_binding_handle(target.intent.binding_id, true).await {
                Ok(handle) => handle,
                Err(error) => return BrowserWriteResult::Failed(error.into()),
            };
            if let Err(error) = validate_browser_write_handle(&handle, false) {
                return BrowserWriteResult::Failed(error.into());
            }
            let handle_id = register_browser_handle(handle.clone());
            let mut target = target;
            target.handle_id = Some(handle_id);
            (handle, target, true, None)
        }
    };
    let (handle, target, newly_registered, picked) = prepared;
    let lock = match acquire_browser_web_lock(
        target.intent.binding_id,
        persist_binding || target.intent.backend == BrowserBindingBackend::Opfs,
    )
    .await
    {
        Ok(lock) => lock,
        Err(error) => {
            if newly_registered {
                release_browser_handle(target.handle_id.expect("registered browser handle"));
            }
            return BrowserWriteResult::Failed(error.into());
        }
    };
    let result =
        run_browser_write_locked(&handle, &target, suggested_name, persist_binding, || {
            bytes_for(payload, picked.as_deref())
        })
        .await;
    let release = release_browser_web_lock(lock).await;
    if let Err(error) = release {
        log::warn!("browser canonical lock release reported an error: {error}");
    }
    if newly_registered
        && matches!(
            result,
            BrowserWriteResult::Cancelled
                | BrowserWriteResult::ExternalChange { .. }
                | BrowserWriteResult::Failed(_)
        )
    {
        release_browser_handle(target.handle_id.expect("registered browser handle"));
    }
    result
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn run_browser_write_locked(
    handle: &wasm_bindgen::JsValue,
    target: &BrowserWriteTarget,
    save_name: &str,
    persist_binding: bool,
    bytes_for: impl FnOnce() -> Result<Vec<u8>, String>,
) -> BrowserWriteResult {
    if target.intent.backend == BrowserBindingBackend::ExternalFile
        && let Err(error) = ensure_write_permission(handle).await
    {
        return BrowserWriteResult::Failed(error.into());
    }
    // The file names the segments its runs read, so the project's results
    // store has them first. Asked for after the permission, which the press
    // allows for a few seconds only.
    rspice_app_state::state::run_store::browser::until_settled().await;
    // Only now is it known which previously refused results this save recovered.
    let bytes = match bytes_for() {
        Ok(bytes) if bytes.len() as u64 > crate::io::project_io::BROWSER_FILE_BYTES => {
            return BrowserWriteResult::Failed(
                crate::io::project_io::BROWSER_FILE_TOO_LARGE
                    .to_owned()
                    .into(),
            );
        }
        Ok(bytes) => bytes,
        Err(error) => return BrowserWriteResult::Failed(error.into()),
    };
    if persist_binding
        && browser_binding_store_supported()
        && let Err(error) = indexed_db_validate_generation(
            target.intent.binding_id,
            &target.intent.project_id,
            target.intent.backend,
            target.intent.persisted_generation,
        )
        .await
    {
        let observed_digest = match read_browser_handle_bytes(handle).await {
            Ok(current) => digest_bytes(&current),
            Err(read_error) => {
                return BrowserWriteResult::Failed(
                    format!(
                        "{error}; the saved file's current contents could not be read: {read_error}"
                    )
                    .into(),
                );
            }
        };
        return BrowserWriteResult::ExternalChange { observed_digest };
    }
    let staged_digest = match target
        .intent
        .publish_bytes(&BrowserStorage(handle), &bytes)
        .await
    {
        Ok(digest) => digest,
        Err(BrowserWriteError::ExternalChange(observed_digest)) => {
            return BrowserWriteResult::ExternalChange { observed_digest };
        }
        Err(error) => return BrowserWriteResult::Failed(error),
    };
    let handle_name = js_sys::Reflect::get(handle, &wasm_bindgen::JsValue::from_str("name"))
        .ok()
        .and_then(|name| name.as_string());
    let display_name = rspice_project::persistence::browser::browser_save_display_name(
        target.intent.backend,
        save_name,
        handle_name.as_deref(),
    );
    let handle_id = target.handle_id.expect("prepared browser handle");
    if persist_binding {
        let commit = classify_browser_binding_commit(
            persist_browser_binding(BrowserBindingPersistRequest {
                binding_id: target.intent.binding_id,
                backend: target.intent.backend,
                project_id: &target.intent.project_id,
                accepted_generation: target.intent.accepted_generation,
                expected_generation: target.intent.persisted_generation,
                handle,
                digest: staged_digest,
                display_name: &display_name,
            })
            .await,
        );
        if let BrowserBindingCommitOutcome::SessionOnly(error) = commit {
            return BrowserWriteResult::SavedSessionOnly {
                handle_id,
                binding_id: target.intent.binding_id,
                backend: target.intent.backend,
                project_id: target.intent.project_id.clone(),
                generation: target.intent.accepted_generation,
                display_name,
                digest: staged_digest,
                persistence_error: error,
            };
        }
    }
    BrowserWriteResult::Saved {
        handle_id,
        binding_id: target.intent.binding_id,
        backend: target.intent.backend,
        project_id: target.intent.project_id.clone(),
        generation: target.intent.accepted_generation,
        display_name,
        digest: staged_digest,
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone, Copy)]
pub(super) enum BrowserPermissionMode {
    Read,
    ReadWrite,
}

/// Permission to write `handle`'s file, asked of the reader only when the
/// browser does not already grant it. A file reopened after a reload is
/// granted for reading only, so its first Save asks; one this tab already
/// writes is never asked again, so a Save never waits on a prompt it does
/// not need.
#[cfg(target_arch = "wasm32")]
async fn ensure_write_permission(handle: &wasm_bindgen::JsValue) -> Result<(), String> {
    let mode = BrowserPermissionMode::ReadWrite;
    let granted = match call_promise_method(handle, "queryPermission", &[permission_options(mode)])
    {
        Ok(query) => await_browser_promise(query, "browser file permission query")
            .await
            .is_ok_and(|state| state.as_string().as_deref() == Some("granted")),
        Err(_) => false,
    };
    if granted {
        return Ok(());
    }
    let permission = call_promise_method(handle, "requestPermission", &[permission_options(mode)])?;
    ensure_browser_permission(permission, mode).await
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn ensure_browser_permission(
    permission: js_sys::Promise,
    mode: BrowserPermissionMode,
) -> Result<(), String> {
    // `requestPermission` may present a browser-owned prompt. Do not impose
    // the storage I/O timeout on a human decision; no file bytes or durable
    // binding state are mutated while this Promise is pending.
    let state = wasm_bindgen_futures::JsFuture::from(permission)
        .await
        .map_err(js_error)?;
    if state.as_string().as_deref() == Some("granted") {
        return Ok(());
    }
    let label = match mode {
        BrowserPermissionMode::Read => "read",
        BrowserPermissionMode::ReadWrite => "read/write",
    };
    Err(format!(
        "{label} permission for the selected project file was denied"
    ))
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn read_browser_handle_bytes(
    handle: &wasm_bindgen::JsValue,
) -> Result<Vec<u8>, String> {
    let file = await_browser_promise(
        call_promise_method(handle, "getFile", &[])?,
        "browser file metadata read",
    )
    .await?;
    let size = js_sys::Reflect::get(&file, &wasm_bindgen::JsValue::from_str("size"))
        .map_err(js_error)?
        .as_f64()
        .ok_or("browser file size is unavailable")?;
    if !size.is_finite() || size < 0.0 || size > crate::io::project_io::BROWSER_FILE_BYTES as f64 {
        return Err(crate::io::project_io::BROWSER_FILE_TOO_LARGE.to_owned());
    }
    let array_buffer = await_browser_promise(
        call_promise_method(&file, "arrayBuffer", &[])?,
        "browser file content read",
    )
    .await?;
    let array = js_sys::Uint8Array::new(&array_buffer);
    let mut bytes = vec![0_u8; array.length() as usize];
    array.copy_to(&mut bytes);
    Ok(bytes)
}

#[cfg(target_arch = "wasm32")]
struct BrowserStorage<'a>(&'a wasm_bindgen::JsValue);

#[cfg(target_arch = "wasm32")]
impl BrowserProjectStorage for BrowserStorage<'_> {
    type Writable = wasm_bindgen::JsValue;

    async fn create_writable(
        &self,
        backend: BrowserBindingBackend,
    ) -> Result<Self::Writable, String> {
        let exclusive_options = js_sys::Object::new();
        set_js_field(
            &exclusive_options,
            "mode",
            &wasm_bindgen::JsValue::from_str("exclusive"),
        )?;
        let arguments = if backend == BrowserBindingBackend::ExternalFile {
            vec![exclusive_options.into()]
        } else {
            Vec::new()
        };
        let writable = call_promise_method(self.0, "createWritable", &arguments)?;
        await_browser_promise(writable, "browser writable creation")
            .await
            .map_err(|error| {
                if backend == BrowserBindingBackend::ExternalFile {
                    format!("exclusive access to the project file is unavailable: {error}")
                } else {
                    error
                }
            })
    }

    async fn write(&self, writable: &Self::Writable, bytes: &[u8]) -> Result<(), String> {
        let array = js_sys::Uint8Array::from(bytes);
        let write = call_promise_method(writable, "write", &[array.into()])?;
        await_browser_promise(write, "browser staged file write")
            .await
            .map(|_| ())
    }

    async fn read(&self) -> Result<Vec<u8>, String> {
        read_browser_handle_bytes(self.0).await
    }

    async fn abort(&self, writable: &Self::Writable) -> Result<(), String> {
        let abort = call_promise_method(writable, "abort", &[])?;
        await_browser_promise(abort, "browser staged file abort")
            .await
            .map(|_| ())
    }

    async fn close(&self, writable: &Self::Writable) -> Result<(), String> {
        let close = call_promise_method(writable, "close", &[])?;
        await_browser_promise(close, "browser staged file publication")
            .await
            .map(|_| ())
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn start_browser_binding_restore(
    receipt: BrowserBindingReceipt,
    complete: impl FnOnce(BrowserRestoreResult) + 'static,
) {
    wasm_bindgen_futures::spawn_local(async move {
        let result = restore_browser_binding(&receipt).await;
        complete(result);
    });
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn restore_browser_binding(
    receipt: &BrowserBindingReceipt,
) -> BrowserRestoreResult {
    if !browser_binding_store_supported() {
        return BrowserRestoreResult::Unsupported(
            "IndexedDB binding persistence is unavailable".to_owned(),
        );
    }
    let binding_key = receipt.binding_id.to_string();
    let record = match indexed_db_get(&binding_key).await {
        Ok(Some(record)) => record,
        Ok(None) => return BrowserRestoreResult::Missing,
        Err(error) => return BrowserRestoreResult::Retryable(error),
    };
    let metadata = match metadata_from_record(&record) {
        Ok(metadata) => metadata,
        // The opaque key alone is not proof that this session owns a corrupt
        // or future record. Leave it untouched so a stale receipt can never
        // delete another project's binding authority.
        Err(error) => return BrowserRestoreResult::Evicted(error),
    };
    let candidate = match BrowserRestoreCandidate::new(metadata, receipt) {
        Ok(candidate) => candidate,
        Err(BrowserRestoreMetadataError::Unowned(error)) => {
            // An unowned record must never be deleted using this receipt.
            return BrowserRestoreResult::Evicted(error);
        }
        Err(BrowserRestoreMetadataError::InvalidOwned(error)) => {
            let _ = indexed_db_delete(&binding_key).await;
            return BrowserRestoreResult::Evicted(error);
        }
    };
    let handle = match receipt.backend {
        BrowserBindingBackend::ExternalFile => {
            match js_sys::Reflect::get(&record, &wasm_bindgen::JsValue::from_str("handle")) {
                Ok(handle) if !handle.is_null() && !handle.is_undefined() => handle,
                _ => {
                    let _ = indexed_db_delete(&binding_key).await;
                    return BrowserRestoreResult::Evicted(
                        "browser binding has no structured-cloned file handle".to_owned(),
                    );
                }
            }
        }
        BrowserBindingBackend::Opfs => {
            match open_opfs_binding_handle(receipt.binding_id, false).await {
                Ok(handle) => handle,
                Err(error) => return BrowserRestoreResult::Retryable(error),
            }
        }
    };
    if let Err(error) = validate_browser_read_handle(
        &handle,
        receipt.backend == BrowserBindingBackend::ExternalFile,
    ) {
        let _ = indexed_db_delete(&binding_key).await;
        return BrowserRestoreResult::Evicted(error);
    }
    let permission = match receipt.backend {
        BrowserBindingBackend::Opfs => "granted".to_owned(),
        BrowserBindingBackend::ExternalFile => match call_promise_method(
            &handle,
            "queryPermission",
            &[permission_options(BrowserPermissionMode::Read)],
        ) {
            Ok(promise) => {
                match await_browser_promise(promise, "browser file permission query").await {
                    Ok(value) => value.as_string().unwrap_or_else(|| "unknown".to_owned()),
                    Err(error) => {
                        return BrowserRestoreResult::Retryable(format!(
                            "browser file permission query failed: {error}"
                        ));
                    }
                }
            }
            Err(error) => return BrowserRestoreResult::Retryable(error),
        },
    };
    if let Err(issue) = candidate.check_permission(&permission) {
        return browser_restore_issue(issue, handle);
    }
    let bytes = match read_browser_handle_bytes(&handle).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return BrowserRestoreResult::Retryable(error);
        }
    };
    // The segments its runs read load from the project's results store before it is read.
    rspice_app_state::state::run_store::browser::preload(&bytes).await;
    match candidate.decode(bytes, &permission) {
        Ok((baseline, binding)) => {
            let baseline = ProjectSnapshot::from_decoded(baseline);
            let handle_id = register_browser_handle(handle);
            BrowserRestoreResult::Restored {
                baseline: Box::new(baseline),
                binding: PersistenceBinding::Browser { handle_id, binding },
            }
        }
        Err(issue) => browser_restore_issue(issue, handle),
    }
}

#[cfg(target_arch = "wasm32")]
fn browser_restore_issue(
    issue: BrowserRestoreIssue,
    handle: wasm_bindgen::JsValue,
) -> BrowserRestoreResult {
    match issue {
        BrowserRestoreIssue::ReconnectRequired(binding) => {
            let handle_id = register_browser_handle(handle);
            BrowserRestoreResult::ReconnectRequired {
                binding: PersistenceBinding::Browser {
                    handle_id,
                    binding: *binding,
                },
            }
        }
        BrowserRestoreIssue::Conflict {
            binding,
            observed_digest,
            reason,
        } => {
            let handle_id = register_browser_handle(handle);
            BrowserRestoreResult::Conflict {
                binding: PersistenceBinding::Browser {
                    handle_id,
                    binding: *binding,
                },
                observed_digest,
                reason,
            }
        }
        BrowserRestoreIssue::Retryable(error) => BrowserRestoreResult::Retryable(error),
    }
}

/// Reopen the project the browser keeps under `binding_id`, as a recent
/// project row asks: the file's handle is taken from the binding store, the
/// browser asks the reader for permission to read it where it must, and the
/// file is read as it is now. The binding is carried on one generation past
/// the stored one, so the open's promotion records what was read.
#[cfg(target_arch = "wasm32")]
pub(crate) fn start_browser_binding_reopen(
    binding_id: uuid::Uuid,
    complete: impl FnOnce(BrowserReopenResult) + 'static,
) {
    wasm_bindgen_futures::spawn_local(async move {
        complete(reopen_browser_binding(binding_id).await);
    });
}

#[cfg(target_arch = "wasm32")]
async fn reopen_browser_binding(binding_id: uuid::Uuid) -> BrowserReopenResult {
    if !browser_binding_store_supported() {
        return BrowserReopenResult::Failed(
            "this browser keeps no project files between sessions".to_owned(),
        );
    }
    let record = match indexed_db_get(&binding_id.to_string()).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            return BrowserReopenResult::Missing(
                "the browser no longer keeps this project".to_owned(),
            );
        }
        Err(error) => return BrowserReopenResult::Failed(error),
    };
    let metadata = match metadata_from_record(&record) {
        Ok(metadata) if metadata.binding_id == binding_id.to_string() => metadata,
        Ok(_) => {
            return BrowserReopenResult::Missing(
                "the browser keeps another project under this entry".to_owned(),
            );
        }
        Err(error) => return BrowserReopenResult::Missing(error),
    };
    let external = metadata.backend == BrowserBindingBackend::ExternalFile;
    let handle = if external {
        match js_sys::Reflect::get(&record, &wasm_bindgen::JsValue::from_str("handle")) {
            Ok(handle) if !handle.is_null() && !handle.is_undefined() => handle,
            _ => {
                return BrowserReopenResult::Missing(
                    "the browser no longer keeps this project's file".to_owned(),
                );
            }
        }
    } else {
        match open_opfs_binding_handle(binding_id, false).await {
            Ok(handle) => handle,
            Err(error) => return BrowserReopenResult::Missing(error),
        }
    };
    if let Err(error) = validate_browser_read_handle(&handle, external) {
        return BrowserReopenResult::Missing(error);
    }
    if external {
        let permission = match call_promise_method(
            &handle,
            "requestPermission",
            &[permission_options(BrowserPermissionMode::Read)],
        ) {
            Ok(permission) => permission,
            Err(error) => return BrowserReopenResult::Failed(error),
        };
        if let Err(error) = ensure_browser_permission(permission, BrowserPermissionMode::Read).await
        {
            return BrowserReopenResult::Denied(error);
        }
    }
    let bytes = match read_browser_handle_bytes(&handle).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return BrowserReopenResult::Missing(format!("its file could not be read: {error}"));
        }
    };
    // The segments its runs read load from the project's results store before it is read.
    rspice_app_state::state::run_store::browser::preload(&bytes).await;
    let Ok(bytes) = ProjectBytes::from_bytes(bytes) else {
        return BrowserReopenResult::Failed(
            "browser project exceeds the supported project-size limit".to_owned(),
        );
    };
    // A file as the browser last kept it reopens on the record as it stands,
    // so a tab that has it open still saves to it. One changed outside RSpice
    // since is accepted as it is now, one generation on, which the open
    // records once it is applied.
    let stored = metadata.accepted_generation;
    let unchanged = metadata
        .accepted_digest
        .parse::<ContentDigest>()
        .is_ok_and(|kept| kept == bytes.digest());
    let accepted = if unchanged {
        stored
    } else {
        stored.saturating_add(1)
    };
    if !browser_generation_is_exact(accepted) {
        return BrowserReopenResult::Failed(
            "browser binding generation is exhausted; open the file with Open project".to_owned(),
        );
    }
    let binding = BrowserBinding {
        receipt: BrowserBindingReceipt {
            binding_id,
            backend: metadata.backend,
            project_id: metadata.project_id,
            accepted_generation: accepted,
            accepted_digest: bytes.digest(),
        },
        display_name: metadata.display_name,
        persisted_generation: Some(stored),
    };
    BrowserReopenResult::Opened {
        handle_id: register_browser_handle(handle),
        binding,
        bytes,
    }
}

/// Whether this browser still keeps the project `binding_id` and its file.
#[cfg(target_arch = "wasm32")]
pub async fn browser_keeps_project(binding_id: uuid::Uuid) -> bool {
    let metadata = match indexed_db_get(&binding_id.to_string()).await {
        Ok(Some(record)) => metadata_from_record(&record),
        Ok(None) => return false,
        // Nothing says that it is gone.
        Err(_) => return true,
    };
    match metadata {
        Ok(metadata) if metadata.backend == BrowserBindingBackend::Opfs => {
            open_opfs_binding_handle(binding_id, false).await.is_ok()
        }
        metadata => metadata.is_ok(),
    }
}

/// Keep `bytes` as a new project called `name` in the browser's storage.
/// `project_id` is the one in them. Returns the id it is kept under.
#[cfg(target_arch = "wasm32")]
pub async fn keep_new_browser_project(
    name: &str,
    project_id: String,
    bytes: Vec<u8>,
) -> Result<uuid::Uuid, String> {
    if !browser_opfs_supported() || !browser_binding_store_supported() {
        return Err("This browser keeps no projects.".to_owned());
    }
    let target = BrowserWriteTarget {
        handle_id: None,
        intent: BrowserWriteIntent::fresh(project_id, BrowserBindingBackend::Opfs),
    };
    let write = BrowserWriteStart::Opfs { target };
    let written = run_browser_write(write, name, true, &mut (), |_, _| Ok(bytes)).await;
    match written {
        BrowserWriteResult::Saved {
            handle_id,
            binding_id,
            ..
        } => {
            release_browser_handle(handle_id);
            Ok(binding_id)
        }
        BrowserWriteResult::SavedSessionOnly {
            handle_id,
            persistence_error,
            ..
        } => {
            release_browser_handle(handle_id);
            Err(not_kept(&persistence_error))
        }
        other => Err(why_not_written(&other)),
    }
}

/// Another version in the place of a saved project, until that one is not
/// needed any more.
#[cfg(target_arch = "wasm32")]
#[must_use = "the version before is only here"]
pub struct ReplacedBrowserProject {
    /// The project file as it is now.
    pub binding: PersistenceBinding,
    before: Vec<u8>,
}

/// Put `bytes` in the place of the project file that `binding` names, as a
/// Save does: nothing is written when something else changed the file.
#[cfg(target_arch = "wasm32")]
pub async fn replace_browser_project(
    binding: &PersistenceBinding,
    bytes: Vec<u8>,
) -> Result<ReplacedBrowserProject, String> {
    let PersistenceBinding::Browser { handle_id, .. } = binding;
    let handle = resolve_browser_handle(*handle_id)?;
    let before = (read_browser_handle_bytes(&handle).await).map_err(|error| not_kept(&error))?;
    let binding = write_over(binding, bytes).await?;
    Ok(ReplacedBrowserProject { binding, before })
}

#[cfg(target_arch = "wasm32")]
impl ReplacedBrowserProject {
    /// Read the project as its file is now, with the results its runs name.
    pub async fn read(&self) -> Result<ProjectSnapshot, String> {
        let PersistenceBinding::Browser { handle_id, binding } = &self.binding;
        let bytes = read_browser_handle_bytes(&resolve_browser_handle(*handle_id)?).await?;
        rspice_app_state::state::run_store::browser::preload(&bytes).await;
        let bytes = ProjectBytes::from_bytes(bytes)
            .map_err(|_| crate::io::project_io::BROWSER_FILE_TOO_LARGE.to_owned())?;
        let (project, _) = BrowserBinding::open(bytes, binding.display_name.clone())
            .map_err(|error| error.to_string())?;
        Ok(ProjectSnapshot::from_decoded(project))
    }

    /// Bring the version before back. Returns what the project file is then.
    pub async fn put_back(self) -> Result<PersistenceBinding, String> {
        write_over(&self.binding, self.before).await
    }
}

/// Write `bytes` in the project file that `binding` names, and say what it is
/// then.
#[cfg(target_arch = "wasm32")]
async fn write_over(
    binding: &PersistenceBinding,
    bytes: Vec<u8>,
) -> Result<PersistenceBinding, String> {
    let PersistenceBinding::Browser { handle_id, binding } = binding;
    let intent = binding
        .prepare_write(binding.receipt.project_id.clone())
        .map_err(|error| not_kept(&error))?;
    intent.validate_generation()?;
    let write = BrowserWriteStart::Existing {
        handle: resolve_browser_handle(*handle_id)?,
        target: BrowserWriteTarget {
            handle_id: Some(*handle_id),
            intent: intent.clone(),
        },
    };
    let name = &binding.display_name;
    let written = run_browser_write(write, name, true, &mut (), |_, _| Ok(bytes)).await;
    let is_durable = matches!(written, BrowserWriteResult::Saved { .. });
    let (BrowserWriteResult::Saved {
        binding_id,
        backend,
        project_id,
        generation,
        display_name,
        digest,
        ..
    }
    | BrowserWriteResult::SavedSessionOnly {
        binding_id,
        backend,
        project_id,
        generation,
        display_name,
        digest,
        ..
    }) = written
    else {
        return Err(why_not_written(&written));
    };
    let receipt = BrowserBindingReceipt {
        binding_id,
        backend,
        project_id,
        accepted_generation: generation,
        accepted_digest: digest,
    };
    let binding = intent
        .accept_publication(digest, receipt, display_name, is_durable)
        .map_err(|error| not_kept(&error))?;
    Ok(PersistenceBinding::Browser {
        handle_id: *handle_id,
        binding,
    })
}

#[cfg(target_arch = "wasm32")]
fn why_not_written(written: &BrowserWriteResult) -> String {
    match written {
        BrowserWriteResult::ExternalChange { .. } => {
            "The project was changed in the meantime, in another tab or by another program."
                .to_owned()
        }
        BrowserWriteResult::Failed(error) => not_kept(error),
        _ => "The browser did not keep the project.".to_owned(),
    }
}

#[cfg(target_arch = "wasm32")]
fn not_kept(error: &dyn std::fmt::Display) -> String {
    format!("The browser did not keep the project: {error}.")
}

#[cfg(target_arch = "wasm32")]
pub(super) struct BrowserBindingPersistRequest<'a> {
    binding_id: uuid::Uuid,
    backend: BrowserBindingBackend,
    project_id: &'a str,
    accepted_generation: u64,
    expected_generation: Option<u64>,
    handle: &'a wasm_bindgen::JsValue,
    digest: ContentDigest,
    display_name: &'a str,
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn persist_browser_binding(
    request: BrowserBindingPersistRequest<'_>,
) -> Result<(), String> {
    let BrowserBindingPersistRequest {
        binding_id,
        backend,
        project_id,
        accepted_generation,
        expected_generation,
        handle,
        digest,
        display_name,
    } = request;
    if !browser_binding_store_supported() {
        return Err("IndexedDB handle persistence is unavailable".to_owned());
    }
    if !browser_generation_is_exact(accepted_generation)
        || expected_generation.is_some_and(|generation| !browser_generation_is_exact(generation))
    {
        return Err(
            "browser binding generation must be a nonzero JavaScript safe integer".to_owned(),
        );
    }
    let record = js_sys::Object::new();
    set_js_field(
        &record,
        "schemaVersion",
        &wasm_bindgen::JsValue::from_f64(BROWSER_BINDING_SCHEMA_VERSION as f64),
    )?;
    set_js_field(
        &record,
        "bindingId",
        &wasm_bindgen::JsValue::from_str(&binding_id.to_string()),
    )?;
    set_js_field(
        &record,
        "projectId",
        &wasm_bindgen::JsValue::from_str(project_id),
    )?;
    set_js_field(
        &record,
        "acceptedGeneration",
        &wasm_bindgen::JsValue::from_f64(accepted_generation as f64),
    )?;
    set_js_field(
        &record,
        "acceptedDigest",
        &wasm_bindgen::JsValue::from_str(&digest.to_string()),
    )?;
    set_js_field(
        &record,
        "backend",
        &wasm_bindgen::JsValue::from_str(browser_backend_name(backend)),
    )?;
    set_js_field(
        &record,
        "displayName",
        &wasm_bindgen::JsValue::from_str(display_name),
    )?;
    if backend == BrowserBindingBackend::ExternalFile {
        set_js_field(&record, "handle", handle)?;
    }
    indexed_db_compare_exchange_put(
        &binding_id.to_string(),
        &record.into(),
        binding_id,
        project_id,
        backend,
        expected_generation,
        accepted_generation,
    )
    .await
}

#[cfg(target_arch = "wasm32")]
pub(super) fn metadata_from_record(
    record: &wasm_bindgen::JsValue,
) -> Result<BrowserBindingMetadata, String> {
    let schema = js_field(record, "schemaVersion")?
        .as_f64()
        .filter(|value| value.is_finite() && value.fract() == 0.0 && *value >= 0.0)
        .ok_or("browser binding schema version is invalid")? as u32;
    Ok(BrowserBindingMetadata {
        schema_version: schema,
        binding_id: js_string_field(record, "bindingId")?,
        project_id: js_string_field(record, "projectId")?,
        accepted_generation: js_u64_field(record, "acceptedGeneration")?,
        accepted_digest: js_string_field(record, "acceptedDigest")?,
        backend: browser_backend_from_name(&js_string_field(record, "backend")?)?,
        display_name: js_string_field(record, "displayName")?,
    })
}

#[cfg(target_arch = "wasm32")]
pub(super) fn js_u64_field(object: &wasm_bindgen::JsValue, name: &str) -> Result<u64, String> {
    js_field(object, name)?
        .as_f64()
        .filter(|value| {
            value.is_finite()
                && value.fract() == 0.0
                && *value > 0.0
                && *value <= MAX_EXACT_BROWSER_GENERATION as f64
        })
        .map(|value| value as u64)
        .ok_or_else(|| format!("browser binding field {name} is missing or invalid"))
}

#[cfg(target_arch = "wasm32")]
pub(super) fn js_field(
    object: &wasm_bindgen::JsValue,
    name: &str,
) -> Result<wasm_bindgen::JsValue, String> {
    js_sys::Reflect::get(object, &wasm_bindgen::JsValue::from_str(name)).map_err(js_error)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn js_string_field(
    object: &wasm_bindgen::JsValue,
    name: &str,
) -> Result<String, String> {
    js_field(object, name)?
        .as_string()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("browser binding field {name} is missing or invalid"))
}

#[cfg(target_arch = "wasm32")]
pub(super) fn set_js_field(
    object: &js_sys::Object,
    name: &str,
    value: &wasm_bindgen::JsValue,
) -> Result<(), String> {
    js_sys::Reflect::set(object, &wasm_bindgen::JsValue::from_str(name), value)
        .map(|_| ())
        .map_err(js_error)
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn indexed_db_get(key: &str) -> Result<Option<wasm_bindgen::JsValue>, String> {
    let database = browser_store::open(&PROJECT_BINDINGS).await?;
    database.read()?.get(key).await
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn indexed_db_validate_generation(
    binding_id: uuid::Uuid,
    project_id: &str,
    backend: BrowserBindingBackend,
    expected_generation: Option<u64>,
) -> Result<(), String> {
    let key = binding_id.to_string();
    let existing = indexed_db_get(&key).await?;
    let metadata = existing.as_ref().map(metadata_from_record).transpose()?;
    validate_binding_generation_commit(
        metadata.as_ref(),
        binding_id,
        project_id,
        backend,
        expected_generation,
        expected_generation.unwrap_or(0).saturating_add(1).max(1),
    )
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn indexed_db_compare_exchange_put(
    key: &str,
    record: &wasm_bindgen::JsValue,
    binding_id: uuid::Uuid,
    project_id: &str,
    backend: BrowserBindingBackend,
    expected_generation: Option<u64>,
    next_generation: u64,
) -> Result<(), String> {
    let database = browser_store::open(&PROJECT_BINDINGS).await?;
    let transaction = database.write()?;
    let existing = transaction.get(key).await?;
    let metadata = existing.as_ref().map(metadata_from_record).transpose()?;
    if let Err(error) = validate_binding_generation_commit(
        metadata.as_ref(),
        binding_id,
        project_id,
        backend,
        expected_generation,
        next_generation,
    ) {
        transaction.abort();
        return Err(error);
    }
    transaction.put(key, record).await?;
    transaction.commit().await
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn indexed_db_delete(key: &str) -> Result<(), String> {
    let database = browser_store::open(&PROJECT_BINDINGS).await?;
    let transaction = database.write()?;
    transaction.delete(key).await?;
    transaction.commit().await
}

/// before the small manifest becomes visible.
#[cfg(target_arch = "wasm32")]
pub(crate) fn start_browser_checkpoint_publish(
    project_prefix: String,
    manifest_key: String,
    snapshot_key: String,
    snapshot: Vec<u8>,
    manifest: String,
    retention_removals: impl FnOnce(Vec<(String, Option<String>)>) -> Vec<String> + 'static,
    complete: impl FnOnce(Result<(), String>) + 'static,
) {
    wasm_bindgen_futures::spawn_local(async move {
        complete(
            publish_browser_checkpoint(
                &project_prefix,
                &manifest_key,
                &snapshot_key,
                &snapshot,
                &manifest,
                retention_removals,
            )
            .await,
        );
    });
}

/// Keep a checkpoint, and remove those that `retention_removals` picks once
/// it is kept.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn publish_browser_checkpoint(
    project_prefix: &str,
    manifest_key: &str,
    snapshot_key: &str,
    snapshot: &[u8],
    manifest: &str,
    retention_removals: impl FnOnce(Vec<(String, Option<String>)>) -> Vec<String>,
) -> Result<(), String> {
    let _writing =
        crate::workbench::lifecycle::project_checkpoint::CheckpointInFlight::new(snapshot_key);
    indexed_db_add_unique(snapshot_key, &js_sys::Uint8Array::from(snapshot).into()).await?;
    let observed = indexed_db_get(snapshot_key)
        .await?
        .ok_or_else(|| "IndexedDB did not retain project checkpoint bytes".to_owned())?;
    let observed = js_sys::Uint8Array::new(&observed).to_vec();
    if observed != snapshot {
        let _ = indexed_db_delete(snapshot_key).await;
        return Err("IndexedDB checkpoint readback did not match staged bytes".to_owned());
    }
    if let Err(error) =
        indexed_db_add_unique(manifest_key, &wasm_bindgen::JsValue::from_str(manifest)).await
    {
        let _ = indexed_db_delete(snapshot_key).await;
        return Err(error);
    }
    let committed = indexed_db_get(manifest_key)
        .await?
        .and_then(|value| value.as_string())
        .ok_or_else(|| "IndexedDB did not retain the checkpoint manifest".to_owned())?;
    if committed != manifest {
        let _ = indexed_db_delete(manifest_key).await;
        let _ = indexed_db_delete(snapshot_key).await;
        return Err("IndexedDB checkpoint manifest readback did not match staged text".to_owned());
    }

    // Retention runs only after the new manifest is committed and
    // read back; the store decides what it keeps from the manifests.
    if let Err(error) = prune_browser_checkpoints(project_prefix, retention_removals).await {
        log::warn!(
            "Browser project checkpoint committed, but retention cleanup was incomplete: {error}"
        );
    }
    Ok(())
}

/// Remove the checkpoints `removals` picks from the project's manifests by
/// key, each manifest before its snapshot.
#[cfg(target_arch = "wasm32")]
async fn prune_browser_checkpoints(
    project_prefix: &str,
    removals: impl FnOnce(Vec<(String, Option<String>)>) -> Vec<String>,
) -> Result<(), String> {
    let mut stored = Vec::new();
    for key in indexed_db_matching_keys(project_prefix, ".manifest").await? {
        let text = indexed_db_get(&key)
            .await?
            .and_then(|value| value.as_string());
        stored.push((key, text));
    }
    for key in removals(stored) {
        let _removing =
            crate::workbench::lifecycle::project_checkpoint::CheckpointInFlight::new(&key);
        indexed_db_delete(&key).await?;
        if let Some(stem) = key.strip_suffix(".manifest") {
            indexed_db_delete(&format!("{stem}.snapshot")).await?;
        }
    }
    Ok(())
}

/// Remove the checkpoints `removals` picks, with no new one published.
#[cfg(target_arch = "wasm32")]
pub(crate) fn start_browser_checkpoint_prune(
    project_prefix: String,
    removals: impl FnOnce(Vec<(String, Option<String>)>) -> Vec<String> + 'static,
    complete: impl FnOnce(Result<(), String>) + 'static,
) {
    wasm_bindgen_futures::spawn_local(async move {
        complete(prune_browser_checkpoints(&project_prefix, removals).await);
    });
}

/// Delete the results stores of the projects this browser keeps nothing else of: no file
/// binding, no checkpoint, and not `open` here. A store is deleted only once every record was
/// read: when they cannot be, every store stays.
#[cfg(target_arch = "wasm32")]
pub(crate) fn start_browser_results_sweep(open: Option<String>) {
    wasm_bindgen_futures::spawn_local(async move {
        match browser_live_projects().await {
            Ok(live) => {
                rspice_app_state::state::run_store::browser::sweep(live.into_iter().chain(open))
                    .await;
            }
            Err(reason) => log::warn!("the results stores were not swept: {reason}"),
        }
    });
}

/// Every project this browser keeps a file binding or a checkpoint of, by id.
#[cfg(target_arch = "wasm32")]
async fn browser_live_projects() -> Result<std::collections::HashSet<String>, String> {
    use crate::workbench::lifecycle::project_checkpoint::browser_record_project;
    let database = browser_store::open(&PROJECT_BINDINGS).await?;
    let keys = database.read()?.keys().await?;
    let mut live = std::collections::HashSet::new();
    for key in keys {
        if let Some(project) = browser_record_project(&key) {
            live.insert(project.to_owned());
            continue;
        }
        // Any other record is a file binding, which names the project it binds.
        let Some(record) = indexed_db_get(&key).await? else {
            continue;
        };
        if let Ok(project) = js_string_field(&record, "projectId") {
            live.insert(project);
        }
    }
    Ok(live)
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn indexed_db_add_unique(
    key: &str,
    value: &wasm_bindgen::JsValue,
) -> Result<(), String> {
    let database = browser_store::open(&PROJECT_BINDINGS).await?;
    let transaction = database.write()?;
    transaction.add(key, value).await.map_err(|error| {
        format!("project checkpoint identity already exists or could not be reserved: {error}")
    })?;
    transaction.commit().await
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn indexed_db_matching_keys(
    prefix: &str,
    suffix: &str,
) -> Result<Vec<String>, String> {
    let database = browser_store::open(&PROJECT_BINDINGS).await?;
    let keys = database.read()?.keys().await?;
    Ok(keys
        .into_iter()
        .filter(|key| key.starts_with(prefix) && key.ends_with(suffix))
        .collect())
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn await_browser_promise(
    promise: js_sys::Promise,
    operation: &str,
) -> Result<wasm_bindgen::JsValue, String> {
    browser_store::await_promise(promise, operation, BROWSER_ASYNC_TIMEOUT_MS).await
}

#[cfg(target_arch = "wasm32")]
pub(super) use rspice_app_state::browser_store::{call as call_value_method, js_error};

#[cfg(target_arch = "wasm32")]
pub(super) fn register_browser_handle(handle: wasm_bindgen::JsValue) -> u64 {
    let id = NEXT_BROWSER_HANDLE_ID.with(|next| {
        let id = next.get();
        next.set(id.checked_add(1).unwrap_or(1));
        id
    });
    BROWSER_FILE_HANDLES.with(|handles| {
        handles.borrow_mut().insert(id, handle);
    });
    id
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn release_browser_handle(id: u64) {
    BROWSER_FILE_HANDLES.with(|handles| {
        handles.borrow_mut().remove(&id);
    });
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn clear_browser_handles() {
    BROWSER_FILE_HANDLES.with(|handles| handles.borrow_mut().clear());
}

#[cfg(target_arch = "wasm32")]
pub(super) fn resolve_browser_handle(id: u64) -> Result<wasm_bindgen::JsValue, String> {
    let handle = BROWSER_FILE_HANDLES
        .with(|handles| handles.borrow().get(&id).cloned())
        .ok_or("the browser project handle is no longer live; choose Save as project copy")?;
    validate_browser_read_handle(&handle, false)?;
    Ok(handle)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn validate_browser_read_handle(
    handle: &wasm_bindgen::JsValue,
    external: bool,
) -> Result<(), String> {
    let kind = js_sys::Reflect::get(handle, &wasm_bindgen::JsValue::from_str("kind"))
        .map_err(js_error)?
        .as_string();
    if kind.as_deref() != Some("file") {
        return Err("browser project handle is not a file handle".to_owned());
    }
    let name = js_sys::Reflect::get(handle, &wasm_bindgen::JsValue::from_str("name"))
        .map_err(js_error)?
        .as_string();
    if name.is_none_or(|name| name.trim().is_empty()) {
        return Err("browser project handle has no valid file name".to_owned());
    }
    let methods: &[&str] = if external {
        &["getFile", "queryPermission", "requestPermission"]
    } else {
        &["getFile"]
    };
    for method in methods {
        let value = js_sys::Reflect::get(handle, &wasm_bindgen::JsValue::from_str(method))
            .map_err(js_error)?;
        if !value.is_function() {
            return Err(format!(
                "browser file handle is missing required method {method}"
            ));
        }
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(super) fn validate_browser_write_handle(
    handle: &wasm_bindgen::JsValue,
    external: bool,
) -> Result<(), String> {
    validate_browser_read_handle(handle, external)?;
    let writable = js_sys::Reflect::get(handle, &wasm_bindgen::JsValue::from_str("createWritable"))
        .map_err(js_error)?;
    if !writable.is_function() {
        return Err("browser file handle is missing required method createWritable".to_owned());
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(super) fn permission_options(mode: BrowserPermissionMode) -> wasm_bindgen::JsValue {
    let options = js_sys::Object::new();
    let mode = match mode {
        BrowserPermissionMode::Read => "read",
        BrowserPermissionMode::ReadWrite => "readwrite",
    };
    let _ = js_sys::Reflect::set(
        &options,
        &wasm_bindgen::JsValue::from_str("mode"),
        &wasm_bindgen::JsValue::from_str(mode),
    );
    options.into()
}

#[cfg(target_arch = "wasm32")]
pub(super) fn browser_web_locks_supported() -> bool {
    browser_lock_manager().is_ok()
}

#[cfg(target_arch = "wasm32")]
pub(super) fn browser_lock_manager() -> Result<wasm_bindgen::JsValue, String> {
    let window = web_sys::window().ok_or("browser window is unavailable")?;
    let navigator = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("navigator"))
        .map_err(js_error)?;
    let locks = js_sys::Reflect::get(&navigator, &wasm_bindgen::JsValue::from_str("locks"))
        .map_err(js_error)?;
    let request = js_sys::Reflect::get(&locks, &wasm_bindgen::JsValue::from_str("request"))
        .map_err(js_error)?;
    if !request.is_function() {
        return Err("Web Locks API is unavailable".to_owned());
    }
    Ok(locks)
}

#[cfg(target_arch = "wasm32")]
pub(super) struct BrowserWebLock {
    release: js_sys::Function,
    request: js_sys::Promise,
    _callback:
        wasm_bindgen::closure::Closure<dyn FnMut(wasm_bindgen::JsValue) -> wasm_bindgen::JsValue>,
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn acquire_browser_web_lock(
    binding_id: uuid::Uuid,
    required: bool,
) -> Result<Option<BrowserWebLock>, String> {
    let locks = match browser_lock_manager() {
        Ok(locks) => locks,
        Err(_error) if !required => return Ok(None),
        Err(error) => return Err(error),
    };
    match try_browser_web_lock(&locks, &format!("rspice-binding-{binding_id}")).await? {
        Some(lock) => Ok(Some(lock)),
        None => Err("the project is being saved in another RSpice tab".to_owned()),
    }
}

/// This tab's hold on the open project's lock, let go when it is dropped:
/// the project closed, or another took its place. The browser lets go of it
/// too when the tab closes or reloads.
#[cfg(target_arch = "wasm32")]
pub(crate) struct BrowserOpenLock(BrowserWebLock);

#[cfg(target_arch = "wasm32")]
impl Drop for BrowserOpenLock {
    fn drop(&mut self) {
        let _ = self.0.release.call0(&wasm_bindgen::JsValue::UNDEFINED);
    }
}

/// What asking for a project's open lock found.
#[cfg(target_arch = "wasm32")]
pub(crate) enum BrowserOpenLockAttempt {
    Held(BrowserOpenLock),
    /// Another tab of this browser holds it.
    HeldElsewhere,
    /// This browser has no locks to tell tabs apart with.
    Unavailable,
}

/// Ask, without waiting, for the lock a tab holds while it has the project
/// kept under `binding_id` open.
#[cfg(target_arch = "wasm32")]
pub(crate) fn start_browser_open_lock(
    binding_id: uuid::Uuid,
    complete: impl FnOnce(BrowserOpenLockAttempt) + 'static,
) {
    wasm_bindgen_futures::spawn_local(async move {
        let attempt = match browser_lock_manager() {
            Ok(locks) => {
                match try_browser_web_lock(&locks, &format!("rspice-open-{binding_id}")).await {
                    Ok(Some(lock)) => BrowserOpenLockAttempt::Held(BrowserOpenLock(lock)),
                    Ok(None) => BrowserOpenLockAttempt::HeldElsewhere,
                    Err(error) => {
                        log::warn!("the open project's tab lock could not be asked for: {error}");
                        BrowserOpenLockAttempt::Unavailable
                    }
                }
            }
            Err(_) => BrowserOpenLockAttempt::Unavailable,
        };
        complete(attempt);
    });
}

/// Take the exclusive lock `name` if no tab holds it; `None` when one does.
#[cfg(target_arch = "wasm32")]
async fn try_browser_web_lock(
    locks: &wasm_bindgen::JsValue,
    name: &str,
) -> Result<Option<BrowserWebLock>, String> {
    use wasm_bindgen::JsCast as _;

    let mut release_resolver = None;
    let release_promise = js_sys::Promise::new(&mut |resolve, _reject| {
        release_resolver = Some(resolve.clone());
    });
    let release = release_resolver.ok_or("could not initialize browser lock release")?;

    let acquired_resolver = std::rc::Rc::new(std::cell::RefCell::new(None));
    let acquired_resolver_for_promise = acquired_resolver.clone();
    let acquired_promise = js_sys::Promise::new(&mut move |resolve, _reject| {
        *acquired_resolver_for_promise.borrow_mut() = Some(resolve.clone());
    });
    let callback_resolver = acquired_resolver.clone();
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
    let request = call_value_method(
        locks,
        "request",
        &[
            wasm_bindgen::JsValue::from_str(name),
            options.into(),
            callback.as_ref().clone(),
        ],
    )?
    .dyn_into::<js_sys::Promise>()
    .map_err(|_| "Web Locks request did not return a Promise".to_owned())?;
    let acquired = match await_browser_promise(acquired_promise, "Web Lock acquisition").await {
        Ok(value) => value.as_bool().unwrap_or(false),
        Err(error) => {
            // Resolve the held promise before returning. If a broken engine
            // invokes the callback late, it immediately releases the lock.
            let _ = release.call0(&wasm_bindgen::JsValue::UNDEFINED);
            callback.forget();
            return Err(error);
        }
    };
    if !acquired {
        let _ = await_browser_promise(request, "unavailable Web Lock cleanup").await;
        return Ok(None);
    }
    Ok(Some(BrowserWebLock {
        release,
        request,
        _callback: callback,
    }))
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn release_browser_web_lock(lock: Option<BrowserWebLock>) -> Result<(), String> {
    let Some(lock) = lock else {
        return Ok(());
    };
    lock.release
        .call0(&wasm_bindgen::JsValue::UNDEFINED)
        .map_err(js_error)?;
    await_browser_promise(lock.request, "Web Lock release")
        .await
        .map(|_| ())
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn open_opfs_binding_handle(
    binding_id: uuid::Uuid,
    create: bool,
) -> Result<wasm_bindgen::JsValue, String> {
    let window = web_sys::window().ok_or("browser window is unavailable")?;
    let navigator = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("navigator"))
        .map_err(js_error)?;
    let storage = js_sys::Reflect::get(&navigator, &wasm_bindgen::JsValue::from_str("storage"))
        .map_err(js_error)?;
    let root = await_browser_promise(
        call_promise_method(&storage, "getDirectory", &[])?,
        "OPFS root access",
    )
    .await?;
    let options = js_sys::Object::new();
    set_js_field(
        &options,
        "create",
        &wasm_bindgen::JsValue::from_bool(create),
    )?;
    let directory = await_browser_promise(
        call_promise_method(
            &root,
            "getDirectoryHandle",
            &[
                wasm_bindgen::JsValue::from_str("rspice-projects"),
                options.clone().into(),
            ],
        )?,
        "OPFS project directory access",
    )
    .await?;
    await_browser_promise(
        call_promise_method(
            &directory,
            "getFileHandle",
            &[
                wasm_bindgen::JsValue::from_str(&format!("{binding_id}.rspiceproj")),
                options.into(),
            ],
        )?,
        "OPFS project file access",
    )
    .await
}

#[cfg(target_arch = "wasm32")]
pub(super) fn call_promise_method(
    receiver: &wasm_bindgen::JsValue,
    name: &str,
    arguments: &[wasm_bindgen::JsValue],
) -> Result<js_sys::Promise, String> {
    use wasm_bindgen::JsCast as _;

    let function = js_sys::Reflect::get(receiver, &wasm_bindgen::JsValue::from_str(name))
        .map_err(js_error)?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| format!("browser object has no callable {name} method"))?;
    let args = js_sys::Array::new();
    for argument in arguments {
        args.push(argument);
    }
    function
        .apply(receiver, &args)
        .map_err(js_error)?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| format!("browser {name} method did not return a Promise"))
}

#[cfg(target_arch = "wasm32")]
pub(super) fn js_error_name(value: &wasm_bindgen::JsValue) -> Option<&str> {
    // Returning an owned string would be simpler, but callers only compare
    // one stable DOMException name. Store neither JS references nor names in
    // lifecycle state.
    match js_sys::Reflect::get(value, &wasm_bindgen::JsValue::from_str("name"))
        .ok()
        .and_then(|name| name.as_string())
        .as_deref()
    {
        Some("AbortError") => Some("AbortError"),
        _ => None,
    }
}
