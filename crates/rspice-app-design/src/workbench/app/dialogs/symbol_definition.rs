//! Importing a symbol into a project library: the draft, the file picker,
//! the check and the publication into the library, the same on native and
//! browser builds.

pub mod import_workflow;
mod render;
mod source_picker;
pub mod state;

pub(in crate::workbench) use render::render_symbol_definition_dialogs;
pub use state::SymbolImportDialogState;

use crate::state::{CellViewRef, ViewType};
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::state::WorkbenchSession;

pub fn open_symbol_import_dialog(
    dialog: &mut SymbolImportDialogState,
    model: &Model,
    wb: &mut WorkbenchSession,
    platform: &PlatformState,
) {
    open_symbol_import_dialog_for(dialog, model, wb, platform, None);
}

/// Open the importer with an explicit project-owned symbol as the preferred
/// electrical binding source. Callers that present their own shared
/// Library/Cell/View selection use this entry point so an unrelated active
/// Design document cannot silently retarget the transaction.
pub fn open_symbol_import_dialog_for(
    dialog: &mut SymbolImportDialogState,
    model: &Model,
    wb: &mut WorkbenchSession,
    platform: &PlatformState,
    preferred_binding_source: Option<&CellViewRef>,
) {
    let Some(target_library) = writable_library_name(model, platform) else {
        wb.prompt("Import symbol needs an open project with a writable design library.");
        return;
    };
    let binding_source = preferred_binding_source
        .cloned()
        .filter(|reference| reference_has_typed_definition(model, reference))
        .or_else(|| {
            selected_symbol_reference(model)
                .filter(|reference| reference_has_typed_definition(model, reference))
        })
        .or_else(|| first_model_bound_symbol_reference(model));
    *dialog = SymbolImportDialogState {
        open: true,
        target_library,
        binding_source,
        ..SymbolImportDialogState::default()
    };
}

fn writable_library_name(model: &Model, platform: &PlatformState) -> Option<String> {
    if !platform.project_lifecycle.is_open() || model.safe_mode.project_read_only() {
        return None;
    }
    model
        .library_manager
        .selected_library
        .as_deref()
        .and_then(|name| {
            model
                .library_manager
                .get_library(name)
                .filter(|library| !library.read_only)
                .map(|library| library.name.clone())
        })
        .or_else(|| {
            model
                .library_manager
                .libraries_sorted()
                .into_iter()
                .find(|library| !library.read_only)
                .map(|library| library.name.clone())
        })
}

fn selected_symbol_reference(model: &Model) -> Option<CellViewRef> {
    let active = &model.workspace.content.active_view;
    if model
        .library_manager
        .get_library(&active.library)
        .and_then(|library| library.get_cell(&active.cell))
        .and_then(|cell| cell.get_view(&active.view))
        .is_some_and(|view| view.view_type == ViewType::Symbol)
    {
        return Some(active.clone());
    }
    let library = model.library_manager.selected_library.as_deref()?;
    let cell = model.library_manager.selected_cell.as_deref()?;
    let view = model.library_manager.selected_view.as_deref()?;
    (model
        .library_manager
        .get_library(library)?
        .get_cell(cell)?
        .get_view(view)?
        .view_type
        == ViewType::Symbol)
        .then(|| CellViewRef::new(library, cell, view))
}

fn first_model_bound_symbol_reference(model: &Model) -> Option<CellViewRef> {
    model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .flat_map(|library| {
            library.cells_sorted().into_iter().flat_map(move |cell| {
                cell.views_sorted()
                    .into_iter()
                    .filter(|view| {
                        view.view_type == ViewType::Symbol
                            && matches!(crate::state::load_model_bound_symbol(view), Ok(Some(_)))
                    })
                    .map(move |view| CellViewRef::new(&library.name, &cell.name, &view.name))
            })
        })
        .next()
}

fn reference_has_typed_definition(model: &Model, reference: &CellViewRef) -> bool {
    model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .is_some_and(|view| matches!(crate::state::load_model_bound_symbol(view), Ok(Some(_))))
}
