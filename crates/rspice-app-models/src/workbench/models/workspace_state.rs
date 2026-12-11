//! What the models feature keeps of a model-file read in flight: whether one
//! is running, and in a browser the entry file it asks the engineer to
//! choose.
//!
//! None of it is engineering data, and none of it outlives the session.

use crate::workbench::state::WorkbenchSession;
use rspice_app_state::workbench::app_state::model::Model;

/// Select a model library, stating on the status bar the model library
/// manager's refusal of a name the project no longer holds. The refusal is
/// about the gesture, so it is prompted, never logged.
pub fn select_library_or_prompt(model: &mut Model, workbench: &mut WorkbenchSession, name: &str) {
    if let Err(refusal) = model.model_library_manager.select_library(name) {
        workbench.prompt(refusal);
    }
}

/// A model-file read in flight.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelsWorkbenchViewState {
    /// One read may parse at a time. Parsing is owned by a native background
    /// thread or a dedicated browser worker; this only says one is running.
    pub model_import_in_progress: bool,
    /// The question the read is waiting on.
    pub dialog: Option<ModelsWorkbenchDialog>,
}

/// A question a model-file read asks before it goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsWorkbenchDialog {
    /// The browser handed over several files: which one is the entry file
    /// that includes the rest.
    #[cfg(target_arch = "wasm32")]
    SelectBrowserImportRoot {
        candidates: Vec<String>,
        selected: usize,
    },
}
