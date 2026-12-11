//! The Models workspace's toolbar.

use crate::state::command_catalog::CommandKey;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::workbench_host::WorkbenchHost;
use crate::workbench::layout::LayoutSpec;

use super::{context_separator, toolbar_icon_command, toolbar_text_command};

/// Save, and Verilog-A's compile. Adding model files is the parts bar's.
const MODELS_TOOLBAR_COMMANDS: [(CommandKey, WorkbenchIcon, Option<&str>); 2] = [
    (ids::SAVE, WorkbenchIcon::Save, None),
    (ids::COMPILE_VERILOG_A, WorkbenchIcon::Netlist, None),
];

pub fn models_tools(ui: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    for (index, (key, icon, label)) in MODELS_TOOLBAR_COMMANDS.into_iter().enumerate() {
        if index == 1 {
            context_separator(ui, layout);
        }
        if let Some(label) = label {
            toolbar_text_command(ui, app, key, icon, label, layout);
        } else {
            toolbar_icon_command(ui, app, key, icon, layout);
        }
    }
}
