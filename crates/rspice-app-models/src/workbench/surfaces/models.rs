//! The Models workspace on the stage.

use egui::Ui;

use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

impl ModelsFeature {
    /// The Models workspace on the stage.
    pub fn show_workspace(cx: &mut Cx<'_, ModelsFeature>, ui: &mut Ui) {
        // Find part… waits while a model written from nothing asks to be
        // saved, and is let go when that question is answered with Cancel.
        let workspace = &cx.state.workspace;
        if !workspace.editor_shown {
            if std::mem::take(&mut cx.state.find_part) {
                rspice_ui_kit::widgets::focus_page_bar_filter(
                    ui.ctx(),
                    super::workspace::PARTS_FILTER,
                );
            }
        } else if workspace.switching.is_none() {
            cx.state.find_part = false;
        }
        super::workspace::show(ui, cx);
    }
}

#[cfg(test)]
mod scale;
