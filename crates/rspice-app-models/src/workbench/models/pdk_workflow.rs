//! Reading one of the project's model files again, and a browser's own files
//! for the first time, off the interface thread.

#[cfg(target_arch = "wasm32")]
use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock};

use egui::Context;

use crate::diagnostics::{LogSeverity, LogSource};
#[cfg(target_arch = "wasm32")]
use crate::workbench::app_state::design_history::publish_model_library_candidate;
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

/// The refusal every read of a model file gives while another is under way.
pub(super) const MODEL_OPERATION_RUNNING: &str =
    "Another model file is being read. Try again once it is in.";

#[cfg(target_arch = "wasm32")]
struct BrowserModelImport {
    authority: BrowserModelImportAuthority,
    result: Result<Option<BrowserParsedModelImport>, String>,
    root_candidates: Option<Vec<String>>,
}

#[cfg(target_arch = "wasm32")]
struct BrowserPendingModelRoot {
    authority: BrowserModelImportAuthority,
    display_name: String,
    files: Vec<(String, Vec<u8>)>,
    candidates: Vec<String>,
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone)]
struct BrowserModelImportAuthority {
    project_id: Option<String>,
    project_revision: u64,
    catalog_revision: u64,
}

#[cfg(target_arch = "wasm32")]
struct BrowserParsedModelImport {
    display_name: String,
    file_count: usize,
    library: crate::state::model_library::ModelLibrary,
}

#[cfg(target_arch = "wasm32")]
use rspice_simulation::model_import::{
    BROWSER_MODEL_IMPORT_PROTOCOL_VERSION, BrowserModelImportWorkerMetadata,
    MAX_MODEL_IMPORT_RESPONSE_BYTES,
};

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct NativeModelImportAuthority {
    project_id: Option<String>,
    project_revision: u64,
    catalog_revision: u64,
}

/// The model file being read again: its library, and the file itself.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct NativeModelReload {
    library: String,
    root: std::path::PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
struct NativeModelImport {
    authority: NativeModelImportAuthority,
    reload: NativeModelReload,
    /// The project's model files with the one read again, or why it was not.
    result: Result<Box<crate::state::model_library::ModelLibraryManager>, String>,
}

#[cfg(not(target_arch = "wasm32"))]
static NATIVE_MODEL_IMPORTS: OnceLock<Mutex<VecDeque<NativeModelImport>>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn native_model_imports() -> &'static Mutex<VecDeque<NativeModelImport>> {
    NATIVE_MODEL_IMPORTS.get_or_init(|| Mutex::new(VecDeque::new()))
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_MODEL_IMPORTS: std::cell::RefCell<std::collections::VecDeque<BrowserModelImport>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    static BROWSER_PENDING_MODEL_ROOT: std::cell::RefCell<Option<BrowserPendingModelRoot>> =
        const { std::cell::RefCell::new(None) };
}

/// A directory holding one model file.
#[cfg(any(test, feature = "test-support"))]
pub fn configured_root(label: &str, file_name: &str, model_name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "rspice-pdk-workflow-{label}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("create configured source root");
    std::fs::write(
        root.join(file_name),
        format!(".model {model_name} NMOS (LEVEL=1)\n"),
    )
    .expect("write configured model source");
    root
}

impl ModelsFeature {
    /// Ask the browser for model files and read them.
    #[cfg(target_arch = "wasm32")]
    pub(in crate::workbench) fn start_model_source_import(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
    ) {
        if cx.state.models_view.model_import_in_progress {
            cx.wb.prompt(MODEL_OPERATION_RUNNING);
            return;
        }
        cx.state.models_view.model_import_in_progress = true;
        if let Err(error) = start_browser_model_import(ctx, cx.model, cx.platform) {
            cx.state.models_view.model_import_in_progress = false;
            cx.model.report_failure("Model file not added", error);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(in crate::workbench) fn select_browser_model_import_root(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
        root_name: String,
    ) {
        let pending = BROWSER_PENDING_MODEL_ROOT.with(|pending| pending.borrow_mut().take());
        let Some(pending) = pending else {
            cx.wb
                .prompt("The files chosen are no longer held. Choose them again.");
            cx.state.models_view.dialog = None;
            return;
        };
        if !pending
            .candidates
            .iter()
            .any(|candidate| candidate == &root_name)
        {
            cx.wb.prompt(format!(
                "'{root_name}' is not one of the selected entry files."
            ));
            BROWSER_PENDING_MODEL_ROOT.with(|slot| *slot.borrow_mut() = Some(pending));
            return;
        }
        let metadata = BrowserModelImportWorkerMetadata {
            protocol_version: BROWSER_MODEL_IMPORT_PROTOCOL_VERSION,
            display_name: pending.display_name.clone(),
            root_name: root_name.clone(),
            file_names: pending.files.iter().map(|(name, _)| name.clone()).collect(),
        };
        let authority = pending.authority.clone();
        let buffers = pending
            .files
            .iter()
            .map(|(_, bytes)| bytes.clone())
            .collect();
        if let Err(error) =
            browser_model_import_worker::start(metadata, buffers, authority, ctx.clone())
        {
            BROWSER_PENDING_MODEL_ROOT.with(|slot| *slot.borrow_mut() = Some(pending));
            cx.model.report_failure("Model file not added", error);
            return;
        }
        cx.state.models_view.dialog = None;
        cx.state.models_view.model_import_in_progress = true;
    }

    /// The question a model-file read is waiting on, wherever the engineer
    /// is: in a browser, which of the files handed over is the entry file.
    pub(in crate::workbench) fn show_model_read_question(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            use super::workspace_state::ModelsWorkbenchDialog;
            use crate::ui::widgets::{Dialog, DialogChoice, DialogSize, select};
            let Some(ModelsWorkbenchDialog::SelectBrowserImportRoot {
                candidates,
                selected,
            }) = cx.state.models_view.dialog.clone()
            else {
                return;
            };
            let mut selection = selected.min(candidates.len().saturating_sub(1));
            const NOTICE: &str = "Choose the one SPICE or Spectre file the others are read \
                                  through. Only that file and the files it includes are read \
                                  and saved.";
            let choice = Dialog::new("Choose the entry file", "Add")
                .description(NOTICE)
                .size(DialogSize::Transaction)
                .primary_enabled(!candidates.is_empty())
                .ghost("Cancel")
                .show(ctx, |ui| {
                    ui.label(NOTICE);
                    ui.add_space(8.0);
                    let picked = candidates
                        .get(selection)
                        .map(String::as_str)
                        .unwrap_or("No file can be read");
                    if let Some(index) = select(
                        ui,
                        "browser-model-import-root",
                        "Entry file",
                        picked,
                        &candidates,
                        ui.available_width().max(1.0),
                    ) {
                        selection = index;
                    }
                });
            match choice {
                DialogChoice::Primary => {
                    if let Some(root) = candidates.get(selection).cloned() {
                        Self::select_browser_model_import_root(cx, ctx, root);
                    }
                }
                DialogChoice::Ghost | DialogChoice::Secondary | DialogChoice::Cancelled => {
                    Self::cancel_browser_model_import_root(cx);
                }
                DialogChoice::None => {
                    if selection != selected {
                        cx.state.models_view.dialog =
                            Some(ModelsWorkbenchDialog::SelectBrowserImportRoot {
                                candidates,
                                selected: selection,
                            });
                    }
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (cx, ctx);
    }

    #[cfg(target_arch = "wasm32")]
    pub(in crate::workbench) fn cancel_browser_model_import_root(cx: &mut Cx<'_, ModelsFeature>) {
        BROWSER_PENDING_MODEL_ROOT.with(|pending| {
            pending.borrow_mut().take();
        });
        cx.state.models_view.dialog = None;
    }

    /// Read the project's model file `library` from its disk again, off the
    /// interface thread: the library changes as one step of Undo once it is
    /// in. Why it cannot be read is said on the status bar.
    pub(in crate::workbench) fn reload_model_file(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
        library: String,
    ) {
        if let Some(refusal) = cx.model.model_file_reload_refusal(&library) {
            cx.wb.prompt(refusal);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if cx.state.reading_model_files() {
                cx.wb.prompt(MODEL_OPERATION_RUNNING);
                return;
            }
            let Some(root) = cx
                .model
                .model_library_manager
                .get_library(&library)
                .and_then(|held| held.root_path.clone())
            else {
                return;
            };
            Self::start_native_model_reload(cx, ctx, NativeModelReload { library, root });
        }
        #[cfg(target_arch = "wasm32")]
        let _ = ctx;
    }

    /// Drains completed model-catalog work and republishes live progress.
    ///
    /// It is called from the frame loop rather than from any one surface,
    /// because an import must finish even if the user has since walked away
    /// from the Models workspace.
    pub fn pump_model_catalog_operations(cx: &mut Cx<'_, ModelsFeature>, ctx: &Context) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = ctx;
            poll_native_model_imports(cx);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ctx;
            poll_browser_model_imports(cx);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_native_model_reload(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
        reload: NativeModelReload,
    ) {
        let authority = capture_native_model_import_authority(cx.model, cx.platform);
        let candidate = cx.model.model_library_manager.clone();
        cx.state.models_view.model_import_in_progress = true;
        let repaint = ctx.clone();
        let spawn = std::thread::Builder::new()
            .name("rspice-model-import".to_owned())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    read_again(candidate, &reload)
                }))
                .unwrap_or_else(|_| {
                    Err(format!(
                        "Reading '{}' stopped unexpectedly, so the project keeps it as it was.",
                        reload.library
                    ))
                });
                let completion = NativeModelImport {
                    authority,
                    reload,
                    result,
                };
                match native_model_imports().lock() {
                    Ok(mut queue) => queue.push_back(completion),
                    Err(poisoned) => poisoned.into_inner().push_back(completion),
                }
                repaint.request_repaint();
            });
        if let Err(error) = spawn {
            cx.state.models_view.model_import_in_progress = false;
            cx.model.report_failure(NOT_RELOADED, error.to_string());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn capture_native_model_import_authority(
    model: &Model,
    platform: &PlatformState,
) -> NativeModelImportAuthority {
    NativeModelImportAuthority {
        project_id: platform
            .project_lifecycle
            .is_open()
            .then(|| model.workspace.content.project.id().to_string()),
        project_revision: model.workspace.content.project.revision().get(),
        catalog_revision: model.model_library_manager.content_stamp(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn native_model_import_authority_is_current(
    authority: &NativeModelImportAuthority,
    model: &Model,
    platform: &PlatformState,
) -> bool {
    authority.project_id
        == platform
            .project_lifecycle
            .is_open()
            .then(|| model.workspace.content.project.id().to_string())
        && authority.project_revision == model.workspace.content.project.revision().get()
        && authority.catalog_revision == model.model_library_manager.content_stamp()
}

/// The title of the notice a reload that did not go in raises.
#[cfg(not(target_arch = "wasm32"))]
const NOT_RELOADED: &str = "Model file not reloaded";

/// `candidate` with the model file `reload` names read again. A library
/// keeps its name, whatever its file is called: a located file need not be
/// named as the library is.
#[cfg(not(target_arch = "wasm32"))]
fn read_again(
    mut candidate: crate::state::model_library::ModelLibraryManager,
    reload: &NativeModelReload,
) -> Result<Box<crate::state::model_library::ModelLibraryManager>, String> {
    candidate.read_library_file_as(&reload.library, &reload.root, None)?;
    Ok(Box::new(candidate))
}

#[cfg(not(target_arch = "wasm32"))]
fn poll_native_model_imports(cx: &mut Cx<'_, ModelsFeature>) {
    let completions = match native_model_imports().lock() {
        Ok(mut queue) => queue.drain(..).collect::<Vec<_>>(),
        Err(poisoned) => poisoned.into_inner().drain(..).collect::<Vec<_>>(),
    };
    for completion in completions {
        cx.state.models_view.model_import_in_progress = false;
        let library = &completion.reload.library;
        // The recheck stops a file read against an older project from going
        // into a newer one.
        if !native_model_import_authority_is_current(&completion.authority, cx.model, cx.platform) {
            cx.model.report_failure(
                NOT_RELOADED,
                format!("The project changed while '{library}' was read; nothing was changed."),
            );
            continue;
        }
        let file = completion.reload.root.file_name().map_or_else(
            || completion.reload.root.display().to_string(),
            |file| file.to_string_lossy().into_owned(),
        );
        match completion.result.and_then(|candidate| {
            cx.model
                .take_reloaded_model_file(*candidate, library, &file)
        }) {
            Ok(message) => {
                cx.wb.prompt(message.clone());
                cx.model
                    .record(LogSeverity::Info, LogSource::Studio, message);
            }
            Err(error) => cx.model.report_failure(NOT_RELOADED, error),
        }
    }
}

#[cfg(any(test, target_arch = "wasm32"))]
fn normalize_browser_directory_member_names(raw_paths: &[String]) -> Result<Vec<String>, String> {
    if raw_paths.is_empty() {
        return Err("The selected model-source folder contains no files.".to_owned());
    }

    let mut directory_root: Option<String> = None;
    let mut members = Vec::with_capacity(raw_paths.len());
    for raw_path in raw_paths {
        let normalized = raw_path.replace('\\', "/");
        let (root, member) = normalized.split_once('/').ok_or_else(|| {
            format!("Browser folder selection did not preserve the relative path for '{raw_path}'.")
        })?;
        if root.is_empty() || member.is_empty() {
            return Err(format!(
                "Browser folder selection returned an invalid relative path '{raw_path}'."
            ));
        }
        if let Some(expected) = directory_root.as_deref() {
            if root != expected {
                return Err(format!(
                    "Browser folder selection returned more than one source root ('{expected}' and '{root}')."
                ));
            }
        } else {
            directory_root = Some(root.to_owned());
        }
        members.push(
            rspice_model_library::source_bundle::normalize_member_path(member).map_err(
                |error| format!("Browser source member '{raw_path}' is invalid: {error}"),
            )?,
        );
    }
    Ok(members)
}

#[cfg(target_arch = "wasm32")]
fn browser_picker_js_error(error: wasm_bindgen::JsValue) -> String {
    use js_sys::Reflect;
    use wasm_bindgen::JsValue;

    error
        .as_string()
        .or_else(|| {
            Reflect::get(&error, &JsValue::from_str("message"))
                .ok()
                .and_then(|message| message.as_string())
        })
        .unwrap_or_else(|| "unknown browser error".to_owned())
}

#[cfg(target_arch = "wasm32")]
async fn pick_browser_model_source_tree() -> Result<Option<Vec<(String, Vec<u8>)>>, String> {
    use js_sys::{Promise, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or_else(|| "Browser window is unavailable.".to_owned())?;
    let document = window
        .document()
        .ok_or_else(|| "Browser document is unavailable.".to_owned())?;
    let input = document
        .create_element("input")
        .map_err(browser_picker_js_error)?
        .dyn_into::<web_sys::HtmlInputElement>()
        .map_err(|_| "Browser could not create a model-source folder picker.".to_owned())?;
    input.set_type("file");
    input.set_multiple(true);
    input
        .set_attribute("webkitdirectory", "")
        .map_err(browser_picker_js_error)?;
    input
        .set_attribute("directory", "")
        .map_err(browser_picker_js_error)?;
    input
        .set_attribute("style", "display:none")
        .map_err(browser_picker_js_error)?;
    input
        .set_attribute("aria-label", "Select model source folder")
        .map_err(browser_picker_js_error)?;
    if !Reflect::has(input.as_ref(), &JsValue::from_str("webkitdirectory"))
        .map_err(browser_picker_js_error)?
    {
        return Err(
            "This browser does not support folder-preserving model-source selection.".to_owned(),
        );
    }
    document
        .body()
        .ok_or_else(|| "Browser document has no body for the source picker.".to_owned())?
        .append_child(&input)
        .map_err(browser_picker_js_error)?;

    let change_input = input.clone();
    let cancel_input = input.clone();
    let selection = Promise::new(&mut |resolve, _reject| {
        let change_resolve = resolve.clone();
        let change_input = change_input.clone();
        let on_change = Closure::once_into_js(move |_event: web_sys::Event| {
            let _ = change_resolve.call1(&JsValue::UNDEFINED, &JsValue::TRUE);
            change_input.remove();
        });
        let cancel_resolve = resolve.clone();
        let cancel_input = cancel_input.clone();
        let on_cancel = Closure::once_into_js(move |_event: web_sys::Event| {
            let _ = cancel_resolve.call1(&JsValue::UNDEFINED, &JsValue::FALSE);
            cancel_input.remove();
        });
        let _ = Reflect::set(input.as_ref(), &JsValue::from_str("onchange"), &on_change);
        let _ = Reflect::set(input.as_ref(), &JsValue::from_str("oncancel"), &on_cancel);
    });
    input.click();
    let selected = JsFuture::from(selection)
        .await
        .map_err(browser_picker_js_error)?
        .as_bool()
        .unwrap_or(false);
    let _ = Reflect::set(
        input.as_ref(),
        &JsValue::from_str("onchange"),
        &JsValue::NULL,
    );
    let _ = Reflect::set(
        input.as_ref(),
        &JsValue::from_str("oncancel"),
        &JsValue::NULL,
    );
    input.remove();
    if !selected {
        return Ok(None);
    }

    let files = input
        .files()
        .ok_or_else(|| "Browser folder selection returned no file list.".to_owned())?;
    let file_count = usize::try_from(files.length())
        .map_err(|_| "Selected source tree exceeds browser file-count limits.".to_owned())?;
    if file_count == 0 {
        return Ok(None);
    }
    if file_count > crate::state::MAX_PROJECT_SOURCE_FILES {
        return Err(format!(
            "Selected model source tree contains {file_count} files; the limit is {}.",
            crate::state::MAX_PROJECT_SOURCE_FILES
        ));
    }

    let mut browser_files = Vec::with_capacity(file_count);
    let mut raw_paths = Vec::with_capacity(file_count);
    for index in 0..files.length() {
        let file = files
            .get(index)
            .ok_or_else(|| format!("Browser omitted selected source file {}.", index + 1))?;
        let relative_path = Reflect::get(file.as_ref(), &JsValue::from_str("webkitRelativePath"))
            .map_err(browser_picker_js_error)?
            .as_string()
            .filter(|path| !path.is_empty())
            .ok_or_else(|| {
                format!(
                    "Browser did not preserve the relative path for selected source '{}'.",
                    file.name()
                )
            })?;
        raw_paths.push(relative_path);
        browser_files.push(file);
    }
    let member_names = normalize_browser_directory_member_names(&raw_paths)?;

    let mut total_bytes = 0usize;
    let mut loaded = Vec::with_capacity(file_count);
    for (name, file) in member_names.into_iter().zip(browser_files) {
        let blob: &web_sys::Blob = file.as_ref();
        let size = blob.size();
        if !size.is_finite() || size < 0.0 {
            return Err(format!(
                "Selected model source '{name}' reported an invalid size."
            ));
        }
        let buffer = JsFuture::from(blob.array_buffer())
            .await
            .map_err(browser_picker_js_error)?;
        let view = Uint8Array::new(&buffer);
        let length = usize::try_from(view.length())
            .map_err(|_| format!("Selected model source '{name}' exceeds browser limits."))?;
        total_bytes = total_bytes
            .checked_add(length)
            .ok_or_else(|| "Selected model source tree size overflowed.".to_owned())?;
        if total_bytes > crate::state::MAX_PROJECT_SOURCE_BUNDLE_BYTES {
            return Err(format!(
                "Selected model source tree exceeds the supported {}-byte limit.",
                crate::state::MAX_PROJECT_SOURCE_BUNDLE_BYTES
            ));
        }
        let mut bytes = vec![0; length];
        view.copy_to(&mut bytes);
        loaded.push((name, bytes));
    }
    loaded.sort_by(|left, right| {
        left.0
            .to_ascii_lowercase()
            .cmp(&right.0.to_ascii_lowercase())
            .then_with(|| left.0.cmp(&right.0))
    });
    Ok(Some(loaded))
}

#[cfg(target_arch = "wasm32")]
fn start_browser_model_import(
    ctx: &Context,
    model: &Model,
    platform: &PlatformState,
) -> Result<(), String> {
    let authority = BrowserModelImportAuthority {
        project_id: platform
            .project_lifecycle
            .is_open()
            .then(|| model.workspace.content.project.id().to_string()),
        project_revision: model.workspace.content.project.revision().get(),
        catalog_revision: model.model_library_manager.content_stamp(),
    };
    let repaint = ctx.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let result = pick_browser_model_source_tree().await;
        match result {
            Ok(Some(files)) => {
                let file_count = files.len();
                let display_name = if file_count == 1 {
                    files[0].0.clone()
                } else {
                    let first_stem = Path::new(&files[0].0)
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .filter(|name| !name.is_empty())
                        .unwrap_or("browser-model");
                    format!("{first_stem}-bundle.lib")
                };
                let candidates = browser_model_root_candidates(&files);
                let root_name = match candidates.as_slice() {
                    [root] => root.clone(),
                    [] => {
                        queue_browser_model_import(BrowserModelImport {
                            authority,
                            result: Err(
                                "None of the files chosen is a SPICE or Spectre model file."
                                    .to_owned(),
                            ),
                            root_candidates: None,
                        });
                        repaint.request_repaint();
                        return;
                    }
                    _ => {
                        BROWSER_PENDING_MODEL_ROOT.with(|pending| {
                            *pending.borrow_mut() = Some(BrowserPendingModelRoot {
                                authority: authority.clone(),
                                display_name,
                                files,
                                candidates: candidates.clone(),
                            });
                        });
                        queue_browser_model_import(BrowserModelImport {
                            authority,
                            result: Ok(None),
                            root_candidates: Some(candidates),
                        });
                        repaint.request_repaint();
                        return;
                    }
                };
                let metadata = BrowserModelImportWorkerMetadata {
                    protocol_version: BROWSER_MODEL_IMPORT_PROTOCOL_VERSION,
                    display_name,
                    root_name,
                    file_names: files.iter().map(|(name, _)| name.clone()).collect(),
                };
                if let Err(error) = browser_model_import_worker::start(
                    metadata,
                    files.into_iter().map(|(_, bytes)| bytes).collect(),
                    authority.clone(),
                    repaint.clone(),
                ) {
                    queue_browser_model_import(BrowserModelImport {
                        authority,
                        result: Err(error),
                        root_candidates: None,
                    });
                    repaint.request_repaint();
                }
            }
            Ok(None) => {
                queue_browser_model_import(BrowserModelImport {
                    authority,
                    result: Ok(None),
                    root_candidates: None,
                });
                repaint.request_repaint();
            }
            Err(error) => {
                queue_browser_model_import(BrowserModelImport {
                    authority,
                    result: Err(error),
                    root_candidates: None,
                });
                repaint.request_repaint();
            }
        }
    });
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn browser_model_root_candidates(files: &[(String, Vec<u8>)]) -> Vec<String> {
    files
        .iter()
        .filter_map(|(name, _)| {
            Path::new(name)
                .extension()
                .and_then(|extension| extension.to_str())
                .filter(|extension| {
                    rspice_core::netlist::MODEL_SOURCE_EXTENSIONS
                        .contains(&extension.to_ascii_lowercase().as_str())
                })
                .map(|_| name.clone())
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
fn queue_browser_model_import(completion: BrowserModelImport) {
    BROWSER_MODEL_IMPORTS.with(|queue| queue.borrow_mut().push_back(completion));
}

#[cfg(target_arch = "wasm32")]
fn poll_browser_model_imports(cx: &mut Cx<'_, ModelsFeature>) {
    let completions =
        BROWSER_MODEL_IMPORTS.with(|queue| queue.borrow_mut().drain(..).collect::<Vec<_>>());
    for completion in completions {
        cx.state.models_view.model_import_in_progress = false;
        browser_model_import_worker::finish();
        let current_project_id = cx
            .platform
            .project_lifecycle
            .is_open()
            .then(|| cx.model.workspace.content.project.id().to_string());
        let authority_current = completion.authority.project_id == current_project_id
            && completion.authority.project_revision
                == cx.model.workspace.content.project.revision().get()
            && completion.authority.catalog_revision
                == cx.model.model_library_manager.content_stamp();
        if let Some(candidates) = completion.root_candidates {
            if authority_current {
                cx.state.models_view.dialog = Some(
                    super::workspace_state::ModelsWorkbenchDialog::SelectBrowserImportRoot {
                        candidates,
                        selected: 0,
                    },
                );
            } else {
                BROWSER_PENDING_MODEL_ROOT.with(|pending| {
                    pending.borrow_mut().take();
                });
                cx.model.report_failure(
                    "Model files not added",
                    "The project changed while the files were chosen. Choose them again.",
                );
            }
            continue;
        }
        let result = completion.result.and_then(|parsed| {
            let Some(parsed) = parsed else {
                return Ok(None);
            };
            if !authority_current {
                return Err(
                    "The project changed while the files were read; nothing was added.".to_owned(),
                );
            }
            let library_name = parsed.library.name.clone();
            if cx
                .model
                .model_library_manager
                .get_library(&library_name)
                .is_some()
            {
                return Err(format!(
                    "The project already holds a model file named '{library_name}'."
                ));
            }
            let mut candidate = cx.model.model_library_manager.clone();
            candidate.add_library(parsed.library);
            if cx.platform.project_lifecycle.is_open() {
                publish_model_library_candidate(
                    cx.model,
                    candidate,
                    &library_name,
                    format!("add the model file {}", parsed.display_name),
                )?;
            } else {
                cx.model.model_library_manager = candidate;
            }
            Ok(Some((library_name, parsed.file_count)))
        });
        match result {
            Ok(Some((library, file_count))) => {
                let message = format!(
                    "Added the model file '{library}', read from {file_count} file{}.",
                    if file_count == 1 { "" } else { "s" }
                );
                cx.model
                    .record(LogSeverity::Info, LogSource::Studio, message);
            }
            // The engineer closed the browser's file chooser.
            Ok(None) => {}
            Err(error) => cx.model.report_failure("Model files not added", error),
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod browser_model_import_worker {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use js_sys::{Array, Object, Reflect, Uint8Array};
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::prelude::*;

    use super::*;

    struct ActiveWorker {
        worker: web_sys::Worker,
        _onmessage: Closure<dyn FnMut(web_sys::MessageEvent)>,
        _onerror: Closure<dyn FnMut(web_sys::ErrorEvent)>,
        _onmessageerror: Closure<dyn FnMut(web_sys::MessageEvent)>,
    }

    impl Drop for ActiveWorker {
        fn drop(&mut self) {
            self.worker.set_onmessage(None);
            self.worker.set_onerror(None);
            self.worker.set_onmessageerror(None);
            self.worker.terminate();
        }
    }

    thread_local! {
        static NEXT_REQUEST_ID: Cell<u32> = const { Cell::new(0) };
        static ACTIVE_WORKER: RefCell<Option<ActiveWorker>> = const { RefCell::new(None) };
    }

    pub(super) fn start(
        metadata: BrowserModelImportWorkerMetadata,
        buffers: Vec<Vec<u8>>,
        authority: BrowserModelImportAuthority,
        repaint: egui::Context,
    ) -> Result<(), String> {
        if ACTIVE_WORKER.with(|active| active.borrow().is_some()) {
            return Err(MODEL_OPERATION_RUNNING.to_owned());
        }
        if metadata.file_names.len() != buffers.len() {
            return Err("Browser model import metadata does not match its buffers.".to_owned());
        }
        let id = NEXT_REQUEST_ID.with(|next| {
            let id = next.get().wrapping_add(1).max(1);
            next.set(id);
            id
        });
        let display_name = metadata.display_name.clone();
        let file_count = metadata.file_names.len();
        let metadata = serde_wasm_bindgen::to_value(&metadata)
            .map_err(|error| format!("Could not encode model-import metadata: {error}"))?;
        let request_buffers = Array::new();
        let transfer = Array::new();
        for bytes in buffers {
            let length = u32::try_from(bytes.len())
                .map_err(|_| "A selected model source exceeds browser array limits.".to_owned())?;
            let view = Uint8Array::new_with_length(length);
            view.copy_from(&bytes);
            transfer.push(&view.buffer());
            request_buffers.push(&view);
        }
        let request = Object::new();
        Reflect::set(&request, &JsValue::from_str("metadata"), &metadata)
            .map_err(js_error_message)?;
        Reflect::set(&request, &JsValue::from_str("buffers"), &request_buffers)
            .map_err(js_error_message)?;

        let options = web_sys::WorkerOptions::new();
        options.set_type(web_sys::WorkerType::Module);
        let worker = web_sys::Worker::new_with_options(&worker_url()?, &options)
            .map_err(js_error_message)?;
        let completed = Rc::new(Cell::new(false));

        let success_authority = authority.clone();
        let success_repaint = repaint.clone();
        let success_completed = Rc::clone(&completed);
        let onmessage = Closure::<dyn FnMut(web_sys::MessageEvent)>::wrap(Box::new(
            move |event: web_sys::MessageEvent| {
                let data = event.data();
                let response_id = numeric_property(&data, "id").unwrap_or(0);
                if response_id != id {
                    return;
                }
                let result = match string_property(&data, "type").as_deref() {
                    Some("model-import-result") => {
                        Reflect::get(&data, &JsValue::from_str("response"))
                            .map_err(js_error_message)
                            .and_then(|response| decode_response(&response))
                            .map(|library| {
                                Some(BrowserParsedModelImport {
                                    display_name: display_name.clone(),
                                    file_count,
                                    library,
                                })
                            })
                    }
                    Some("model-import-error") | Some("error") => {
                        Err(string_property(&data, "error")
                            .or_else(|| string_property(&data, "message"))
                            .unwrap_or_else(|| "Browser model parser worker failed.".to_owned()))
                    }
                    _ => return,
                };
                complete_once(
                    &success_completed,
                    &success_repaint,
                    success_authority.clone(),
                    result,
                );
            },
        ));
        worker.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

        let error_authority = authority.clone();
        let error_repaint = repaint.clone();
        let error_completed = Rc::clone(&completed);
        let onerror = Closure::<dyn FnMut(web_sys::ErrorEvent)>::wrap(Box::new(
            move |event: web_sys::ErrorEvent| {
                complete_once(
                    &error_completed,
                    &error_repaint,
                    error_authority.clone(),
                    Err(if event.message().is_empty() {
                        "Browser model parser worker failed.".to_owned()
                    } else {
                        event.message()
                    }),
                );
            },
        ));
        worker.set_onerror(Some(onerror.as_ref().unchecked_ref()));

        let message_authority = authority;
        let message_repaint = repaint;
        let message_completed = completed;
        let onmessageerror = Closure::<dyn FnMut(web_sys::MessageEvent)>::wrap(Box::new(
            move |_event: web_sys::MessageEvent| {
                complete_once(
                    &message_completed,
                    &message_repaint,
                    message_authority.clone(),
                    Err("Browser model parser worker returned an unreadable message.".to_owned()),
                );
            },
        ));
        worker.set_onmessageerror(Some(onmessageerror.as_ref().unchecked_ref()));

        let message = Object::new();
        Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("run-model-import"),
        )
        .map_err(js_error_message)?;
        Reflect::set(
            &message,
            &JsValue::from_str("id"),
            &JsValue::from_f64(f64::from(id)),
        )
        .map_err(js_error_message)?;
        Reflect::set(&message, &JsValue::from_str("request"), &request)
            .map_err(js_error_message)?;
        ACTIVE_WORKER.with(|active| {
            *active.borrow_mut() = Some(ActiveWorker {
                worker: worker.clone(),
                _onmessage: onmessage,
                _onerror: onerror,
                _onmessageerror: onmessageerror,
            });
        });
        if let Err(error) = worker.post_message_with_transfer(&message, &transfer) {
            finish();
            return Err(format!(
                "Could not dispatch browser model import: {}",
                js_error_message(error)
            ));
        }
        Ok(())
    }

    pub(super) fn finish() {
        ACTIVE_WORKER.with(|active| {
            active.borrow_mut().take();
        });
    }

    fn complete_once(
        completed: &Cell<bool>,
        repaint: &egui::Context,
        authority: BrowserModelImportAuthority,
        result: Result<Option<BrowserParsedModelImport>, String>,
    ) {
        if completed.replace(true) {
            return;
        }
        queue_browser_model_import(BrowserModelImport {
            authority,
            result,
            root_candidates: None,
        });
        repaint.request_repaint();
    }

    fn decode_response(
        value: &JsValue,
    ) -> Result<crate::state::model_library::ModelLibrary, String> {
        let protocol = numeric_property(value, "protocolVersion")
            .ok_or_else(|| "Model-import worker response has no protocol version.".to_owned())?;
        if protocol != u32::from(BROWSER_MODEL_IMPORT_PROTOCOL_VERSION) {
            return Err(format!(
                "Unsupported model-import worker protocol {protocol}."
            ));
        }
        let bytes =
            Reflect::get(value, &JsValue::from_str("libraryBytes")).map_err(js_error_message)?;
        let bytes = Uint8Array::new(&bytes);
        let length = usize::try_from(bytes.length())
            .map_err(|_| "Model-import worker response exceeds host limits.".to_owned())?;
        if length == 0 || length > MAX_MODEL_IMPORT_RESPONSE_BYTES {
            return Err(format!(
                "Model-import worker response contains {length} bytes; the supported range is 1..={MAX_MODEL_IMPORT_RESPONSE_BYTES}."
            ));
        }
        let mut encoded = vec![0; length];
        bytes.copy_to(&mut encoded);
        serde_json::from_slice(&encoded)
            .map_err(|error| format!("Model-import worker returned invalid library data: {error}"))
    }

    fn worker_url() -> Result<String, String> {
        Reflect::get(
            &js_sys::global(),
            &JsValue::from_str("__RSPICE_SIM_WORKER_URL"),
        )
        .map_err(js_error_message)?
        .as_string()
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| "Browser model parser worker URL is unavailable.".to_owned())
    }

    fn string_property(value: &JsValue, property: &str) -> Option<String> {
        Reflect::get(value, &JsValue::from_str(property))
            .ok()
            .and_then(|value| value.as_string())
    }

    fn numeric_property(value: &JsValue, property: &str) -> Option<u32> {
        Reflect::get(value, &JsValue::from_str(property))
            .ok()
            .and_then(|value| value.as_f64())
            .filter(|value| {
                value.is_finite()
                    && *value >= 0.0
                    && *value <= f64::from(u32::MAX)
                    && value.fract() == 0.0
            })
            .map(|value| value as u32)
    }

    fn js_error_message(error: JsValue) -> String {
        error
            .as_string()
            .or_else(|| {
                Reflect::get(&error, &JsValue::from_str("message"))
                    .ok()
                    .and_then(|message| message.as_string())
            })
            .unwrap_or_else(|| "unknown JavaScript error".to_owned())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::workbench::models::tests::harness;

    #[test]
    fn browser_directory_selection_strips_only_the_selected_root() {
        let members = normalize_browser_directory_member_names(&[
            "vendor-pdk/corners/tt.scs".to_owned(),
            "vendor-pdk/models/mos/device.scs".to_owned(),
            "vendor-pdk/models/bjt/device.scs".to_owned(),
        ])
        .expect("browser-relative directory paths are preserved");
        assert_eq!(
            members,
            [
                "corners/tt.scs",
                "models/mos/device.scs",
                "models/bjt/device.scs"
            ]
        );
    }

    #[test]
    fn browser_directory_selection_rejects_flattened_or_mixed_roots() {
        let flattened = normalize_browser_directory_member_names(&["device.scs".to_owned()])
            .expect_err("a browser must preserve the selected relative path");
        assert!(flattened.contains("did not preserve"), "{flattened}");

        let mixed = normalize_browser_directory_member_names(&[
            "first/device.scs".to_owned(),
            "second/device.scs".to_owned(),
        ])
        .expect_err("one import cannot silently combine directory roots");
        assert!(mixed.contains("more than one source root"), "{mixed}");
    }

    #[test]
    fn a_file_read_again_waits_for_the_project_it_was_read_for() {
        let root = configured_root("background", "background.lib", "background_n");
        let path = root.join("background.lib");
        let mut state = harness();
        state.open_project_session();
        state.model.model_library_manager.clear();
        state
            .model
            .model_library_manager
            .load_library_file(&path, None)
            .expect("the model file loads");
        std::fs::write(&path, ".model background_b nmos\n").expect("the file changes on disk");
        let authority = capture_native_model_import_authority(&state.model, &state.platform);
        assert!(native_model_import_authority_is_current(
            &authority,
            &state.model,
            &state.platform
        ));

        let read = read_again(
            state.model.model_library_manager.clone(),
            &NativeModelReload {
                library: "background".to_owned(),
                root: path,
            },
        )
        .expect("the file reads again");
        let holds = |manager: &crate::state::model_library::ModelLibraryManager| {
            manager
                .get_library("background")
                .is_some_and(|library| library.models.contains_key("background_b"))
        };
        assert!(holds(&read));
        assert!(!holds(&state.model.model_library_manager));

        state.model.model_library_manager.add_library(
            crate::state::model_library::ModelLibrary::new("concurrent-change"),
        );
        assert!(!native_model_import_authority_is_current(
            &authority,
            &state.model,
            &state.platform
        ));

        std::fs::remove_dir_all(root).expect("remove background source root");
    }

    #[test]
    fn background_authority_binds_the_exact_project_lifecycle() {
        let mut state = harness();
        state.open_project_session();
        let authority = capture_native_model_import_authority(&state.model, &state.platform);
        assert!(native_model_import_authority_is_current(
            &authority,
            &state.model,
            &state.platform
        ));

        state.close_project_session();
        assert!(!native_model_import_authority_is_current(
            &authority,
            &state.model,
            &state.platform
        ));
    }
}
