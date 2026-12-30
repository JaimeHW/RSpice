//! The line selected in the Reference view: both runs' values, the tolerance
//! rule in full, how far the change was allowed to go, and, for a signal
//! compared at several points, how many of them came to what.

use egui::Ui;
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::section_header_words;

use crate::workbench::design_system::property_row;
use crate::workbench::state::VerificationSessionState;
use crate::workbench::surfaces::verify::reference::selected_reference;

pub(super) fn reference(ui: &mut Ui, session: &VerificationSessionState) {
    let Some(facts) = selected_reference(session) else {
        muted_inspector_copy(ui, "No signal is selected.");
        return;
    };
    section_header_words(
        ui,
        &facts.title,
        (!facts.result.is_empty()).then_some(facts.result),
    );
    for (label, value) in &facts.rows {
        property_row(ui, label, value);
    }
    if facts.points.is_empty() {
        return;
    }
    section_header_words(ui, "Points", None);
    for (label, value) in &facts.points {
        property_row(ui, label, value);
    }
}
