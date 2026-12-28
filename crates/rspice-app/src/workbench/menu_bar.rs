//! Menu action layer.
//!
//! These modules implement the *behavior* behind the application menus —
//! file/project workflows with dirty-state confirmation, exports, simulation
//! control, design checks, Verilog-A cache management, examples and help.
//! Rendering lives in the workbench title-bar menu module, which dispatches
//! into the functions re-exported here.

mod file_menu;
use rspice_app_results::workbench::menu_bar::waveform_export;

pub(crate) use file_menu::{
    FileMenuAction, dispatch_file_menu_action, request_exit,
    require_project_save_confirmation_if_dirty,
};

use crate::workbench::app_state::AppState;

/// Open the dataset export form over the view that is showing, or say why no
/// view can be exported.
pub(crate) fn open_dataset_export_picker(state: &mut AppState) {
    match waveform_export::dataset_export_form(state.results_reads()) {
        Ok(form) => state.results.dataset_export = Some(Box::new(form)),
        Err(message) => state.prompt_warning(message),
    }
}
