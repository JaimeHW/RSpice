//! The envelope-following form: the carriers the envelope rides on, the slow
//! window it is walked over, and how the periodic solve it starts from is
//! obtained.
//!
//! Every time field here carries its unit inside the control rather than in
//! the caption, because an envelope step and a carrier period differ by orders
//! of magnitude and a bare number beside a bare number is the one place that
//! has been misread.

use egui::{Response, Ui};
use rspice_simulation_contract::design_names::DesignNameKind;

use crate::quantity::StatedUnit;
use crate::simulation::dialog::EnvelopeDialogState;
use crate::workbench::surfaces::simulate::drafts;

use super::{
    FormNames, QuantityPresentationPolicy, UiNumberLocale, field_cell, input_row, mono_input,
    mono_input_with_suffix, name_input_row, named_periodic_source_row, select_mono_with_response,
};

pub(super) const ENVELOPE_FIELD_LABELS: [&str; 7] = [
    "Carrier tones",
    "Envelope stop",
    "Envelope step",
    "Harmonic order",
    "Modulation sources",
    "Initial periodic solve",
    "Output schedule",
];

pub(super) const ENVELOPE_INITIAL_SOLVE_CHOICES: &[&str] =
    &["HB", "PSS", "Transient spectral estimate"];

pub(super) const ENVELOPE_ADAPTIVE_CHOICES: &[&str] = &[
    "Adaptive solver samples",
    "Fixed envelope step",
    "Event-aligned only",
];

pub(super) const ENVELOPE_HARMONIC_ORDER_HELPER: &str = "positive integer";

/// A time field whose unit is painted inside the control.
pub(super) fn envelope_time_input_row(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Response {
    drafts::expect_unit(ui, StatedUnit::of("s"), policy, locale);
    field_cell(ui, label, None, |ui| {
        mono_input_with_suffix(ui, label, value, "s")
    })
}

/// The harmonic-order field, with the domain it accepts beside its caption.
pub(super) fn envelope_harmonic_order_row(ui: &mut Ui, value: &mut String) -> Response {
    drafts::expect_list(ui);
    field_cell(
        ui,
        ENVELOPE_FIELD_LABELS[3],
        Some(ENVELOPE_HARMONIC_ORDER_HELPER),
        |ui| mono_input(ui, ENVELOPE_FIELD_LABELS[3], value, super::value_width(ui)),
    )
}

/// A mono choice row, in the grid or stacked under its own label.
pub(super) fn envelope_choice_row(
    ui: &mut Ui,
    label: &str,
    options: &[&str],
    value: &mut usize,
) -> bool {
    let add_control = |ui: &mut Ui| {
        let options = options
            .iter()
            .map(|option| (*option).to_owned())
            .collect::<Vec<_>>();
        let current = options.get(*value).map_or("Choose one", String::as_str);
        let salt = format!("analysis-envelope-field-{}-{label}", ui.id().value());
        let selection =
            select_mono_with_response(ui, &salt, label, current, &options, ui.available_width());
        if label == ENVELOPE_FIELD_LABELS[6] {
            selection.response.on_hover_text(
                "Output controls can override this schedule with a strobe interval or explicit reporting times.",
            );
        }
        if let Some(index) = selection.picked {
            *value = index;
            true
        } else {
            false
        }
    };

    field_cell(ui, label, None, add_control)
}

/// The modulation-source row: the design's periodic sources, or a declared list.
pub(super) fn envelope_modulation_source_row(
    ui: &mut Ui,
    value: &mut String,
    circuit_sources: &[String],
    names: FormNames<'_>,
) {
    let stale = names.stale(DesignNameKind::Source, true, value);
    named_periodic_source_row(ui, ENVELOPE_FIELD_LABELS[4], value, circuit_sources, stale);
}

/// Render the envelope-following fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut EnvelopeDialogState,
    envelope_modulation_sources: &[String],
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    super::switch_row(ui, "Multirate solver", &mut setup.multirate_enabled);
    name_input_row(ui, ENVELOPE_FIELD_LABELS[0], &mut setup.carrier_tones);
    envelope_time_input_row(
        ui,
        ENVELOPE_FIELD_LABELS[1],
        &mut setup.stop_time,
        policy,
        locale,
    );
    envelope_time_input_row(
        ui,
        ENVELOPE_FIELD_LABELS[2],
        &mut setup.envelope_step,
        policy,
        locale,
    );
    envelope_harmonic_order_row(ui, &mut setup.harmonic_order).on_hover_text(if setup.multirate_enabled {
        "Harmonic order applies to each independent carrier unless overridden below."
    } else { "Periodic initialization uses the carriers' common period. Harmonic order sets the upper frequency to the first carrier × order." });
    envelope_modulation_source_row(
        ui,
        &mut setup.modulation_sources,
        envelope_modulation_sources,
        names,
    );
    if !setup.multirate_enabled {
        envelope_choice_row(
            ui,
            ENVELOPE_FIELD_LABELS[5],
            ENVELOPE_INITIAL_SOLVE_CHOICES,
            &mut setup.initial_periodic_solve_idx,
        );
    }
    envelope_choice_row(
        ui,
        ENVELOPE_FIELD_LABELS[6],
        ENVELOPE_ADAPTIVE_CHOICES,
        &mut setup.adaptive_mode_idx,
    );
    if setup.multirate_enabled {
        multirate_fields(ui, setup, names, policy, locale);
    } else {
        initializer_fields(ui, setup, policy, locale);
    }
}

fn multirate_fields(
    ui: &mut Ui,
    setup: &mut EnvelopeDialogState,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    use super::{choice_row, design_name_row, input_row_enabled, sub_header, switch_row};
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod as Linear;
    let c = &mut setup.multirate;
    sub_header(ui, "Slow-time integration");
    switch_row(ui, "Adaptive integration", &mut c.adaptive);
    let mut method = usize::from(c.bdf2);
    choice_row(
        ui,
        "Integration method",
        &["Backward Euler", "BDF2"],
        &mut method,
    );
    c.bdf2 = method == 1;
    envelope_time_input_row(ui, "Maximum slow step", &mut c.maximum_step, policy, locale);
    ui.add_enabled_ui(c.adaptive, |ui| {
        envelope_time_input_row(ui, "Minimum slow step", &mut c.minimum_step, policy, locale);
        for (label, value) in [
            ("Relative error tolerance", &mut c.relative_tolerance),
            (
                "Voltage error tolerance (V)",
                &mut c.voltage_absolute_tolerance,
            ),
            (
                "Current error tolerance (A)",
                &mut c.current_absolute_tolerance,
            ),
            (
                "Auxiliary error tolerance",
                &mut c.auxiliary_absolute_tolerance,
            ),
            ("Maximum rejections per step", &mut c.maximum_rejections),
        ] {
            input_row(ui, label, value);
        }
    });
    input_row(ui, "Maximum accepted steps", &mut c.maximum_steps);
    sub_header(ui, "Carrier solution");
    for (label, value) in [
        ("Harmonic orders (optional)", &mut c.harmonics),
        ("Collocation points (optional)", &mut c.collocation_points),
    ] {
        drafts::expect_list(ui);
        input_row(ui, label, value);
    }
    design_name_row(
        ui,
        "AC-only source tones",
        DesignNameKind::Source,
        true,
        &mut c.source_tones,
        names,
    );
    input_row_enabled(
        ui,
        "Mixing order (blank: full grid)",
        &mut c.max_mixing_order,
        setup
            .carrier_tones
            .split([',', ';', '\n'])
            .filter(|s| !s.trim().is_empty())
            .count()
            > 1,
    );
    input_row_enabled(
        ui,
        "Oversampling per carrier",
        &mut c.oversample,
        c.collocation_points.trim().is_empty(),
    );
    switch_row(
        ui,
        "DC operating point initial guess",
        &mut c.dc_initialization,
    );
    envelope_time_input_row(
        ui,
        "Waveform default step",
        &mut c.source_time_step,
        policy,
        locale,
    );
    for (label, value) in [
        ("Newton relative tolerance", &mut c.solver_relative),
        ("Newton current tolerance (A)", &mut c.solver_current),
        ("Newton voltage tolerance (V)", &mut c.solver_voltage),
        ("Newton iteration limit", &mut c.solver_iterations),
        ("Maximum Newton backtracks", &mut c.solver_backtracks),
    ] {
        input_row(ui, label, value);
    }
    let mut method = match c.linear_method {
        Linear::Auto => 0,
        Linear::Direct => 1,
        Linear::Krylov => 2,
    };
    choice_row(
        ui,
        "Linear solver",
        &["Automatic", "Direct", "Krylov"],
        &mut method,
    );
    c.linear_method = match method {
        1 => Linear::Direct,
        2 => Linear::Krylov,
        _ => Linear::Auto,
    };
    ui.add_enabled_ui(c.linear_method != Linear::Direct, |ui| {
        for (label, value) in [
            ("Krylov restart vectors", &mut c.linear_restart),
            ("Krylov restart cycles", &mut c.linear_cycles),
            ("Linear relative tolerance", &mut c.linear_relative),
        ] {
            input_row(ui, label, value);
        }
    });
    sub_header(ui, "Source-event tolerances");
    for (label, value) in [
        ("Charge conservation (C)", &mut c.event_charge),
        ("Flux conservation (Wb)", &mut c.event_flux),
        ("Event current (A)", &mut c.event_current),
        ("Event voltage (V)", &mut c.event_voltage),
        ("Current rate (A/s)", &mut c.event_current_rate),
        ("Voltage rate (V/s)", &mut c.event_voltage_rate),
    ] {
        input_row(ui, label, value);
    }
}

fn initializer_fields(
    ui: &mut Ui,
    setup: &mut EnvelopeDialogState,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    use super::{choice_row, input_row, sub_header, switch_row};
    if setup.initial_periodic_solve_idx == 2 {
        return;
    }
    sub_header(ui, "Initializer solver");
    let controls = &mut setup.initialization;
    input_row(ui, "Iteration limit", &mut controls.max_iterations);
    input_row(ui, "Relative tolerance", &mut controls.reltol);
    input_row(ui, "Absolute tolerance", &mut controls.abstol);
    input_row(ui, "Newton damping", &mut controls.damping);
    switch_row(ui, "Solver logging", &mut controls.verbose);
    if setup.initial_periodic_solve_idx == 1 {
        input_row(
            ui,
            "Stabilization periods",
            &mut controls.pss_stabilization_periods,
        );
        envelope_time_input_row(ui, "Stabilization time", &mut controls.pss_stabilization_time, policy, locale)
            .on_hover_text("A positive time replaces the stabilization periods. Empty or zero uses the period count.");
        input_row(ui, "Points per period", &mut controls.pss_points_per_period);
        choice_row(
            ui,
            "Shooting integration",
            &["Auto", "Euler", "Trap", "Gear2", "TrapGear"],
            &mut controls.pss_integration_idx,
        );
    } else {
        input_row(ui, "Minimum damping", &mut controls.hb_min_damping);
        input_row(ui, "Oversampling", &mut controls.hb_oversample);
        input_row(
            ui,
            "Collocation points",
            &mut controls.hb_collocation_points,
        );
        switch_row(ui, "Force Krylov", &mut controls.hb_use_krylov);
        input_row(ui, "GMRES restart", &mut controls.hb_gmres_restart);
        switch_row(ui, "Source stepping", &mut controls.hb_source_stepping);
        switch_row(ui, "Exact Jacobian", &mut controls.hb_exact_jacobian);
    }
}
