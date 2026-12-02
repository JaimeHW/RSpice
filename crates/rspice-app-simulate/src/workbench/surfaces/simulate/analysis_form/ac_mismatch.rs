//! The AC mismatch form: `.AC`'s band, then the DC mismatch form's rows for
//! the expression the spread is measured on, how wide a spread is reported,
//! and which variation sources are included in it.

use egui::Ui;

use rspice_simulation_contract::design_names::DesignNameKind;

use crate::simulation::plan::AcMismatchDraft;

use super::{
    FormNames, QuantityPresentationPolicy, UiNumberLocale, hinted_design_name_row,
    hinted_input_row, switch_row,
};

/// Render the AC mismatch fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut AcMismatchDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    super::ac::band(ui, &mut setup.sweep, policy, locale);
    // The probe grammar is the engine card's, as on the DC mismatch form.
    hinted_design_name_row(
        ui,
        "Output expression",
        Some("V(n[,ref]) or I(elem)"),
        DesignNameKind::Signal,
        false,
        &mut setup.output_expression,
        names,
    );
    hinted_input_row(
        ui,
        "Sigma multiplier",
        &mut setup.sigma_multiplier,
        "quoted multiple",
    );
    hinted_input_row(
        ui,
        "Contributor limit",
        &mut setup.contributor_limit,
        "0 keeps all",
    );
    // A contributor is kept by its largest share anywhere in the band.
    hinted_input_row(
        ui,
        "Share threshold",
        &mut setup.share_threshold,
        "empty keeps all",
    );
    switch_row(ui, "Process variation", &mut setup.include_process);
    switch_row(ui, "Local mismatch", &mut setup.include_mismatch);
    let defaults = rspice_core::netlist::StatisticalMomentOptions::default();
    hinted_input_row(
        ui,
        "Moment relative tolerance",
        &mut setup.moment_relative_tolerance,
        &defaults.relative_tolerance.to_string(),
    );
    hinted_input_row(
        ui,
        "Maximum moment points",
        &mut setup.moment_max_points,
        &defaults.max_points.to_string(),
    );
}
