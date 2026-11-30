//! The AC sweep form: what it sweeps, the frequency band, and how the band is
//! divided.
//!
//! The point field is named by the sweep mode beside it, because decades,
//! octaves and a total count are three different quantities. Its label is
//! resolved rather than written.

use egui::Ui;

use crate::quantity::QuantityInputKind;
use crate::workbench::app_state::AcSetup;

use super::{
    FormNames, QuantityPresentationPolicy, SWEEP_KINDS, UiNumberLocale, choice_row, input_row,
    quantity_input_row, sweep_point_field_label, variable_sweep,
};

/// Render the AC sweep fields: what the sweep steps, then, while it steps
/// frequency, the band.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut AcSetup,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    if variable_sweep::rows(ui, &mut setup.over, names, policy, locale) {
        band(ui, setup, policy, locale);
    }
}

/// The band's rows: where it starts and stops, and how it is divided. A swept
/// transfer function's band is these rows alone, for it steps frequency only.
pub(super) fn band(
    ui: &mut Ui,
    setup: &mut AcSetup,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    quantity_input_row(
        ui,
        "Start",
        &mut setup.fstart,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Stop",
        &mut setup.fstop,
        QuantityInputKind::Frequency,
        policy,
        locale,
    );
    input_row(ui, sweep_point_field_label(setup.sweep), &mut setup.points);
    choice_row(ui, "Spacing", SWEEP_KINDS, &mut setup.sweep);
}
