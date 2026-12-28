//! Choosing the symbol source file.
//!
//! Native and browser variants: a file dialog on the desktop, a file input
//! in the browser.

use rspice_design::foreign_schematic::decode_foreign_text;

use super::state::SymbolImportDialogState;
#[cfg(not(target_arch = "wasm32"))]
use crate::io::file_exchange::MAX_SYMBOL_DEFINITION_IMPORT_BYTES;

const SYMBOL_SOURCE_FILTER_NAME: &str = "LTspice symbol";
const SYMBOL_SOURCE_EXTENSIONS: &[&str] = &["asy"];

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn pick_symbol_source(state: &mut SymbolImportDialogState) {
    let Some(path) = crate::io::native_window::FileDialog::new()
        .add_filter(SYMBOL_SOURCE_FILTER_NAME, SYMBOL_SOURCE_EXTENSIONS)
        .pick_file()
    else {
        return;
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let result = std::fs::metadata(&path)
        .map_err(|error| format!("Could not inspect {name}: {error}"))
        .and_then(|metadata| {
            if metadata.len() > MAX_SYMBOL_DEFINITION_IMPORT_BYTES {
                Err(format!(
                    "Selected {name} exceeds the supported {MAX_SYMBOL_DEFINITION_IMPORT_BYTES}-byte size limit"
                ))
            } else {
                std::fs::read(&path)
                    .map(|bytes| decode_foreign_text(&bytes))
                    .map_err(|error| format!("Could not read {name}: {error}"))
            }
        });
    match result {
        Ok(text) => state.accept_source(name, text),
        Err(error) => state.source_error = Some(error),
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
enum BrowserSymbolImportResult {
    Cancelled,
    Failed(String),
    Loaded(crate::workbench::browser::file_import::PickedTextFile),
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
struct BrowserSymbolImportCompletion {
    token: crate::workbench::browser::file_import::TextImportToken,
    result: BrowserSymbolImportResult,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_SYMBOL_IMPORT_RESULT: std::cell::RefCell<Option<BrowserSymbolImportCompletion>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_arch = "wasm32")]
pub(super) fn pick_symbol_source(state: &mut SymbolImportDialogState) {
    if state.picker_token.is_some() {
        state.source_error = Some("A symbol definition picker is already open".to_owned());
        return;
    }
    let token = match crate::workbench::browser::file_import::try_begin_text_import(
        crate::workbench::browser::file_import::BrowserTextImportKind::SymbolDefinition,
    ) {
        Ok(token) => token,
        Err(error) => {
            state.source_error = Some(error);
            return;
        }
    };
    state.picker_token = Some(token);
    state.source_error = None;
    crate::workbench::browser::file_import::pick_text_file(
        SYMBOL_SOURCE_FILTER_NAME,
        SYMBOL_SOURCE_EXTENSIONS,
        move |result| {
            if !crate::workbench::browser::file_import::text_import_is_current(token) {
                return;
            }
            let result = match result {
                Ok(Some(file)) => BrowserSymbolImportResult::Loaded(file),
                Ok(None) => BrowserSymbolImportResult::Cancelled,
                Err(error) => BrowserSymbolImportResult::Failed(error),
            };
            BROWSER_SYMBOL_IMPORT_RESULT.with(|slot| {
                *slot.borrow_mut() = Some(BrowserSymbolImportCompletion { token, result });
            });
        },
    );
}

#[cfg(target_arch = "wasm32")]
pub(super) fn consume_symbol_source_result(state: &mut SymbolImportDialogState) {
    let Some(completion) = BROWSER_SYMBOL_IMPORT_RESULT.with(|slot| slot.borrow_mut().take())
    else {
        return;
    };
    if state.picker_token != Some(completion.token)
        || !crate::workbench::browser::file_import::finish_text_import(completion.token)
    {
        return;
    }
    state.picker_token = None;
    match completion.result {
        BrowserSymbolImportResult::Cancelled => {}
        BrowserSymbolImportResult::Failed(error) => state.source_error = Some(error),
        BrowserSymbolImportResult::Loaded(file) => {
            let text = decode_foreign_text(&file.original_bytes.unwrap_or_default());
            state.accept_source(file.name, text);
        }
    }
}
