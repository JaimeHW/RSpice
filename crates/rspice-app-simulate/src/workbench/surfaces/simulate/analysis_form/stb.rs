//! The loop-stability forms: the probe the loop is broken at, and the band the
//! response is measured over, at the operating point or around a periodic
//! steady state, a harmonic balance's or a PSS's.

use egui::Ui;

use crate::quantity::QuantityInputKind;
use crate::simulation::dialog::StbDialogState;
use crate::workbench::app_state::design_names::DesignNames;
use rspice_simulation_contract::stb_draft::StbLoop;

use super::{
    FormNames, QuantityPresentationPolicy, SWEEP_KINDS, UiNumberLocale, choice_row,
    hinted_quantity_input_row, hinted_switch_row, input_row, quantity_input_row, stb_probe,
    sweep_point_field_label, switch_row,
};

/// What a swept frequency is around a periodic steady state: the loop's own
/// sideband, the one the probe breaks it at. Every other sideband the pump
/// converts through stays closed.
const SIDEBAND_ZERO: &str = "sideband 0, the only one the probe breaks the loop at";

/// What the contour is drawn from around a periodic steady state.
const CONTOUR_AT_SIDEBAND_ZERO: &str = "drawn from the loop gain at sideband 0";

/// Render the loop-stability fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut StbDialogState,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    loop_fields(ui, setup, names, policy, locale, false);
}

/// Render the fields of the loop gain around a periodic steady state, a
/// harmonic balance's or a PSS's: the same fields, whose band is the loop's
/// own sideband, as their hovers say.
pub(super) fn periodic_fields(
    ui: &mut Ui,
    setup: &mut StbDialogState,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    loop_fields(ui, setup, names, policy, locale, true);
}

fn loop_fields(
    ui: &mut Ui,
    setup: &mut StbDialogState,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
    around_harmonic_balance: bool,
) {
    let design = names.names;
    stb_probe::row(
        ui,
        names,
        &mut setup.probe_source,
        &mut setup.probe_reference,
    );
    loop_row(ui, design, setup);
    for (label, value) in [
        ("Start", &mut setup.start_freq),
        ("Stop", &mut setup.stop_freq),
    ] {
        if around_harmonic_balance {
            hinted_quantity_input_row(
                ui,
                label,
                SIDEBAND_ZERO,
                value,
                QuantityInputKind::Frequency,
                policy,
                locale,
            );
        } else {
            quantity_input_row(
                ui,
                label,
                value,
                QuantityInputKind::Frequency,
                policy,
                locale,
            );
        }
    }
    input_row(
        ui,
        sweep_point_field_label(setup.sweep_type_idx),
        &mut setup.num_points,
    );
    choice_row(ui, "Spacing", SWEEP_KINDS, &mut setup.sweep_type_idx);
    if around_harmonic_balance {
        hinted_switch_row(
            ui,
            "Nyquist contour",
            &mut setup.compute_nyquist,
            CONTOUR_AT_SIDEBAND_ZERO,
        );
    } else {
        switch_row(ui, "Nyquist contour", &mut setup.compute_nyquist);
    }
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
