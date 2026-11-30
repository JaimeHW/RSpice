//! The loop-stability form: the probe the loop is broken at, and the band the
//! response is measured over.

use egui::Ui;

use crate::quantity::QuantityInputKind;
use crate::simulation::dialog::StbDialogState;
use crate::workbench::app_state::design_names::DesignNames;
use rspice_simulation_contract::stb_draft::StbLoop;

use super::{
    FormNames, QuantityPresentationPolicy, SWEEP_KINDS, UiNumberLocale, choice_row, input_row,
    quantity_input_row, stb_probe, sweep_point_field_label, switch_row,
};

/// Render the loop-stability fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut StbDialogState,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    let design = names.names;
    stb_probe::row(
        ui,
        names,
        &mut setup.probe_source,
        &mut setup.probe_reference,
    );
    loop_row(ui, design, setup);
    quantity_input_row(
        ui,
        "Start",
        &mut setup.start_freq,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Stop",
        &mut setup.stop_freq,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    input_row(
        ui,
        sweep_point_field_label(setup.sweep_type_idx),
        &mut setup.num_points,
    );
    choice_row(ui, "Spacing", SWEEP_KINDS, &mut setup.sweep_type_idx);
    switch_row(ui, "Nyquist contour", &mut setup.compute_nyquist);
}

/// The loop a differential probe measures, shown only while the chosen probe
/// is one. Choosing a differential probe starts on its differential loop;
/// choosing a one-probe loop drops the choice. A design that cannot be read
/// changes nothing.
fn loop_row(ui: &mut Ui, design: &DesignNames, setup: &mut StbDialogState) {
    if design.unavailable_reason().is_some() || design.design().is_empty() {
        if setup.pair.is_none() {
            return;
        }
    } else if !design.is_differential_probe(&setup.probe_source) {
        setup.pair = None;
        return;
    }
    let current = setup.pair.get_or_insert(StbLoop::Differential);
    let labels = StbLoop::ALL.map(StbLoop::label);
    let mut index = StbLoop::ALL
        .iter()
        .position(|candidate| candidate == current)
        .unwrap_or(0);
    if choice_row(ui, "Loop", &labels, &mut index) {
        *current = StbLoop::ALL[index];
    }
}
