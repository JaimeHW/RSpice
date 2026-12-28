//! Reading one of the project's model files again, off the interface thread.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock};

use egui::Context;

#[cfg(not(target_arch = "wasm32"))]
use crate::diagnostics::{LogSeverity, LogSource};
#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

/// The refusal every read of a model file gives while another is under way.
pub(super) const MODEL_OPERATION_RUNNING: &str =
    "Another model file is being read. Try again once it is in.";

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
    /// The model file read again, or why it was not.
    result: Result<Box<crate::state::model_library::ModelLibrary>, String>,
}

#[cfg(not(target_arch = "wasm32"))]
static NATIVE_MODEL_IMPORTS: OnceLock<Mutex<VecDeque<NativeModelImport>>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn native_model_imports() -> &'static Mutex<VecDeque<NativeModelImport>> {
    NATIVE_MODEL_IMPORTS.get_or_init(|| Mutex::new(VecDeque::new()))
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
    /// Read the project's model file `library` from its disk again, off the
    /// interface thread: the library changes as one step of Undo once it is
    /// in. Why it cannot be read is said in a notice.
    pub(in crate::workbench) fn reload_model_file(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
        library: String,
    ) {
        if let Some(refusal) = cx.model.model_file_reload_refusal(&library) {
            cx.wb.prompt_warning(refusal);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if cx.state.reading_model_files() {
                cx.wb.prompt_warning(MODEL_OPERATION_RUNNING);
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

    /// Take the model files read again since the last frame.
    ///
    /// It is called from the frame loop rather than from any one surface,
    /// because a reload must finish even if the engineer has since left the
    /// Models workspace. A browser holds no file it can read again.
    pub(in crate::workbench) fn take_reloaded_model_files(cx: &mut Cx<'_, ModelsFeature>) {
        #[cfg(not(target_arch = "wasm32"))]
        poll_native_model_imports(cx);
        #[cfg(target_arch = "wasm32")]
        let _ = cx;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_native_model_reload(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
        reload: NativeModelReload,
    ) {
        let authority = capture_native_model_import_authority(cx.model, cx.platform);
        let held = (cx.model.model_library_manager)
            .get_library(&reload.library)
            .cloned();
        cx.state.models_view.model_import_in_progress = true;
        let repaint = ctx.clone();
        let spawn = std::thread::Builder::new()
            .name("rspice-model-import".to_owned())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    read_again(held, &reload)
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

/// The model file `reload` names, held by the project as `held`, read
/// again. A library keeps its name, whatever its file is called: a located
/// file need not be named as the library is.
#[cfg(not(target_arch = "wasm32"))]
fn read_again(
    held: Option<crate::state::model_library::ModelLibrary>,
    reload: &NativeModelReload,
) -> Result<Box<crate::state::model_library::ModelLibrary>, String> {
    crate::state::model_library::ModelLibraryManager::library_read_again(
        held,
        &reload.library,
        &reload.root,
    )
    .map(Box::new)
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
        match completion
            .result
            .and_then(|read| cx.model.take_reloaded_model_file(*read, &file))
        {
            Ok(message) => {
                cx.wb.prompt(message.clone());
                cx.model
                    .record(LogSeverity::Info, LogSource::Studio, message);
            }
            Err(error) => cx.model.report_failure(NOT_RELOADED, error),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::workbench::models::tests::harness;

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
            state
                .model
                .model_library_manager
                .get_library("background")
                .cloned(),
            &NativeModelReload {
                library: "background".to_owned(),
                root: path,
            },
        )
        .expect("the file reads again");
        assert!(read.models.contains_key("background_b"));
        assert!(
            !(state.model.model_library_manager.get_library("background"))
                .is_some_and(|library| library.models.contains_key("background_b"))
        );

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
