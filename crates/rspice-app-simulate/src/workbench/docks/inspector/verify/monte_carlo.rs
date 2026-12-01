//! The Monte Carlo view's inspector subject: the specification or the trial
//! the reader chose, or else the campaign behind the sheet's statistics (its
//! trials, seed, sampling and duration), which the view itself never states.

use egui::Ui;

use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::surfaces::verify::monte_carlo_inspector;

/// Paint the chosen specification or trial, or else the campaign.
pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    monte_carlo_inspector(ui, cx);
}
