//! The Models workspace's toolbar.

use crate::state::command_catalog::CommandKey;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::workbench_host::WorkbenchHost;
use crate::workbench::layout::LayoutSpec;
use crate::workbench::models::commands::ModelsCommand;

use super::toolbar_text_command;

/// Bring model files into the project, and start a model of its own. Saving
/// the project is the first tool of every workspace's toolbar, and saving
/// the model being edited its editor's.
const MODELS_TOOLBAR_COMMANDS: [(CommandKey, WorkbenchIcon, &str); 2] = [
    (
        ids::ADD_MODEL_FILE,
        WorkbenchIcon::Add,
        "Add model file\u{2026}",
    ),
    (
        ModelsCommand::ModelNew.key(),
        WorkbenchIcon::NewFile,
        "New model\u{2026}",
    ),
];

pub fn models_tools(ui: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    for (key, icon, label) in MODELS_TOOLBAR_COMMANDS {
        toolbar_text_command(ui, app, key, icon, label, layout);
    }
}
