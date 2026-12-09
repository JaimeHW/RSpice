//! Model catalog, PDK sections and authenticated includes.

// The page the workspace drew before its redesign; unrouted while the new
// design is reviewed, and removed with it once the design is approved.
#[allow(dead_code)]
mod manager;

use egui::Ui;

use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

impl ModelsFeature {
    /// The Models & PDKs workspace on the stage.
    pub fn show_workspace(cx: &mut Cx<'_, ModelsFeature>, ui: &mut Ui) {
        super::workspace::show(ui, cx);
    }
}

#[cfg(test)]
mod scale;
