//! The periodic loop-stability form: the probe the loop is broken at, and the
//! bounds a periodic orbit is called unstable by.

use egui::Ui;

use crate::simulation::dialog::PstbDialogState;

use super::{FormNames, input_row, stb_probe, switch_row};

/// Render the periodic loop-stability fields.
pub(super) fn fields(ui: &mut Ui, setup: &mut PstbDialogState, names: FormNames<'_>) {
    // The same element STB designates, chosen the same way, so a probe name
    // that matches nothing on the drawing is refused by name rather than
    // failing in the solver.
    stb_probe::row(ui, names, &mut setup.probe, &mut setup.probe_reference);
    input_row(ui, "Harmonics", &mut setup.max_harmonics);
    input_row(ui, "Unstable above", &mut setup.stability_threshold);
    switch_row(ui, "Detect subharmonics", &mut setup.detect_subharmonics);
}
