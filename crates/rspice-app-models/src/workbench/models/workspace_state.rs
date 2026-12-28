//! What the models feature keeps of a model file being read again: whether
//! one is.
//!
//! None of it is engineering data, and none of it outlives the session.

use crate::workbench::state::WorkbenchSession;
use rspice_app_state::workbench::app_state::model::Model;

/// Select a model library, stating on the status bar the model library
/// manager's refusal of a name the project no longer holds. The refusal is
/// about the gesture, so it is prompted, never logged.
pub fn select_library_or_prompt(model: &mut Model, workbench: &mut WorkbenchSession, name: &str) {
    if let Err(refusal) = model.model_library_manager.select_library(name) {
        workbench.prompt_warning(refusal);
    }
}

/// A model file being read again.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelsWorkbenchViewState {
    /// One file is read at a time, on a thread of its own; this only says one
    /// is.
    pub model_import_in_progress: bool,
}
