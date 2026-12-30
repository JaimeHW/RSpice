//! Import LTspice symbol: a vendor's `.asy` made into a cell bound to the
//! subcircuit it names, the same on native and browser builds.

pub mod import_workflow;
mod model_file;
mod render;
mod source_picker;
pub mod state;

pub use model_file::SymbolModelFile;
pub(in crate::workbench) use render::render_symbol_definition_dialogs;
pub use state::SymbolImportDialogState;

use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::state::WorkbenchSession;

/// Open Import LTspice symbol on the selected library, or the first the
/// reader may write.
pub fn open_symbol_import_dialog(
    dialog: &mut SymbolImportDialogState,
    model: &Model,
    wb: &mut WorkbenchSession,
    platform: &PlatformState,
) {
    if !platform.project_lifecycle.is_open() || model.safe_mode.project_read_only() {
        wb.prompt_warning("Import LTspice symbol needs an open project.");
        return;
    }
    let libraries = model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .filter(|library| !library.read_only)
        .map(|library| library.name.clone())
        .collect::<Vec<_>>();
    let Some(first) = libraries.first().cloned() else {
        wb.prompt_warning("Import LTspice symbol needs a library it can write to.");
        return;
    };
    let library = model
        .library_manager
        .selected_library
        .clone()
        .filter(|selected| libraries.contains(selected))
        .unwrap_or(first);
    *dialog = SymbolImportDialogState {
        open: true,
        library,
        libraries,
        ..SymbolImportDialogState::default()
    };
}
