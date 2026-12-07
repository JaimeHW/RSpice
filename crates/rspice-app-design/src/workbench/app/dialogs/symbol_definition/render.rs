//! Symbol definition dialog rendering.

use egui::Context;

use super::SymbolImportDialogState;
use super::import_workflow::render_symbol_import_dialog;
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

#[cfg(target_arch = "wasm32")]
use super::source_picker;

/// Draw the symbol import over its draft and the model.
pub(in crate::workbench) fn render_symbol_definition_dialogs(
    symbol_import: &mut SymbolImportDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    #[cfg(target_arch = "wasm32")]
    source_picker::consume_symbol_source_result(symbol_import);
    render_symbol_import_dialog(symbol_import, model, workbench, ctx);
}
