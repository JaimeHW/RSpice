//! QPSS tone and solver authoring with the small-signal analyses that consume
//! its independent-phase orbit. Each analysis retains its own source,
//! observation, sideband selection, frequency axis and numerical controls.

mod noise;

use egui::Ui;

use rspice_simulation_contract::design_names::DesignNameKind;

use crate::quantity::StatedUnit;
use crate::simulation::placed_sources::PlacedRfPort;
use crate::simulation::plan::{
    QpspSidebandSelection, QpssDraft, QuasiPeriodicAcDraft, QuasiPeriodicNoiseDraft,
    QuasiPeriodicSParameterDraft, QuasiPeriodicTransferDraft,
};
use crate::workbench::surfaces::simulate::drafts;

use super::{
    FormNames, QuantityPresentationPolicy, UiNumberLocale, action_line, choice_row,
    design_name_row, design_name_row_enabled, design_name_set_row, frequency_sweep_fields,
    full_width_field, hinted_choice_row, hinted_design_name_row, hinted_input_row,
    hinted_input_row_enabled, hinted_name_input_row, hinted_switch_row, input_row,
    input_row_enabled, name_input_row, placed_port_row, quantity_input_row, sub_header_removable,
    switch_row,
};

/// Render the QPSS fields.
pub(super) fn shooting_fields(ui: &mut Ui, setup: &mut QpssDraft, names: FormNames<'_>) {
    name_input_row(ui, "Tone frequencies", &mut setup.tones);
    name_input_row(ui, "Harmonic orders", &mut setup.harmonics);
    input_row(
        ui,
        "Mixing order (blank: full grid)",
        &mut setup.max_mixing_order,
    );
    drafts::expect_list(ui);
    input_row(
        ui,
        "Collocation points (optional)",
        &mut setup.collocation_points,
    );
    hinted_input_row_enabled(
        ui,
        "Oversampling per tone",
        &mut setup.oversample,
        "One sampling count for every tone, or one count per tone, separated by commas.",
        setup.collocation_points.trim().is_empty(),
    );
    hinted_design_name_row(
        ui,
        "AC-only source tones",
        Some(
            "Each AC-only source's tone, as V1=1, V2=2. SIN, PULSE and other waveforms run at \
             their own frequencies.",
        ),
        DesignNameKind::Source,
        true,
        &mut setup.source_tones,
        names,
    );
    switch_row(
        ui,
        "Initialize from DC operating point",
        &mut setup.dc_initialization,
    );
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod as Method;
    let mut method = match setup.linear_method {
        Method::Auto => 0,
        Method::Direct => 1,
        Method::Krylov => 2,
    };
    choice_row(
        ui,
        "Linear solver",
        &["Automatic", "Direct", "Krylov (matrix-free)"],
        &mut method,
    );
    setup.linear_method = match method {
        1 => Method::Direct,
        2 => Method::Krylov,
        _ => Method::Auto,
    };
    let iterative = setup.linear_method != Method::Direct;
    hinted_input_row_enabled(
        ui,
        "Krylov restart vectors",
        &mut setup.krylov_restart,
        "From 8 to 64: each restart cycle uses up to this many vectors.",
        iterative,
    );
    input_row_enabled(
        ui,
        "Maximum restart cycles",
        &mut setup.krylov_cycles,
        iterative,
    );
    input_row_enabled(
        ui,
        "Linear relative tolerance",
        &mut setup.linear_tolerance,
        iterative,
    );
    input_row(ui, "Max iterations", &mut setup.max_iterations);
    input_row(ui, "Relative tolerance", &mut setup.relative_tolerance);
    input_row(
        ui,
        "Current tolerance (A)",
        &mut setup.current_absolute_tolerance,
    );
    input_row(
        ui,
        "Voltage tolerance (V)",
        &mut setup.voltage_absolute_tolerance,
    );
    input_row(ui, "Maximum backtracks", &mut setup.max_backtracks);
    hinted_switch_row(
        ui,
        "Autonomous oscillator",
        &mut setup.autonomous,
        "Solves one free-running frequency while the other tones stay fixed. The QPAC, \
         QPXF and QPNOISE analyses that read it need nonzero probe offsets: the \
         oscillator's absolute phase has no finite DC response.",
    );
    // The oscillator rows are greyed rather than hidden outside autonomous
    // mode: a row that disappears takes its reason with it, and moves every
    // row below it.
    let autonomous = setup.autonomous;
    design_name_row_enabled(
        ui,
        "Oscillator node",
        DesignNameKind::Net,
        &mut setup.oscillator_node,
        names,
        autonomous,
    );
    hinted_input_row_enabled(
        ui,
        "Free tone number",
        &mut setup.oscillator_tone,
        "Tone numbers start at 1. The tone's frequency above is the starting guess. \
         Sources must drive only the other tones.",
        autonomous,
    );
    drafts::expect_list(ui);
    input_row_enabled(
        ui,
        "Phase tuple (blank: fundamental)",
        &mut setup.oscillator_phase_tuple,
        autonomous,
    );
    input_row_enabled(
        ui,
        "Startup amplitude (V peak)",
        &mut setup.oscillator_amplitude,
        autonomous,
    );
    input_row_enabled(
        ui,
        "Minimum oscillation (V peak)",
        &mut setup.oscillator_minimum_amplitude,
        autonomous,
    );
    input_row_enabled(
        ui,
        "Maximum relative frequency step",
        &mut setup.oscillator_frequency_step,
        autonomous,
    );
    hinted_input_row_enabled(
        ui,
        "Additional startup seeds",
        &mut setup.oscillator_seeds,
        "Each seed is node,amplitude,phase in degrees, separated by semicolons, such as \
         quadrature,0.1,-90. Seeds start the selected tuple; they do not drive the circuit.",
        autonomous,
    );
}

/// Render the QPAC fields.
pub(super) fn ac_fields(
    ui: &mut Ui,
    setup: &mut QuasiPeriodicAcDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    hinted_name_input_row(
        ui,
        "Explicit probe offsets (optional)",
        &mut setup.explicit_offsets,
        "Offsets in Hz, in increasing order; blank sweeps the range below. A tuple k \
         selects the physical frequency offset + k\u{b7}tones.",
    );
    ui.add_enabled_ui(setup.explicit_offsets.trim().is_empty(), |ui| {
        frequency_sweep_fields(ui, &mut setup.sweep, policy, locale);
    });
    design_name_row(
        ui,
        "Input source",
        DesignNameKind::Source,
        false,
        &mut setup.input_source,
        names,
    );
    design_name_row(
        ui,
        "Output",
        DesignNameKind::Net,
        false,
        &mut setup.output_node,
        names,
    );
    design_name_row(
        ui,
        "Output ref",
        DesignNameKind::Net,
        false,
        &mut setup.output_ref,
        names,
    );
    for (label, tuple) in [
        ("Input lattice", &mut setup.input_lattice),
        ("Output lattice", &mut setup.output_lattice),
    ] {
        hinted_name_input_row(
            ui,
            label,
            tuple,
            "One signed integer per QPSS tone. The selected QPSS analysis must keep both \
             tuples.",
        );
    }
    input_row(ui, "Drive magnitude (V or A)", &mut setup.magnitude);
    input_row(ui, "Drive phase (degrees)", &mut setup.phase_degrees);
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod as Method;
    let mut method = match setup.linear_method {
        Method::Auto => 0,
        Method::Direct => 1,
        Method::Krylov => 2,
    };
    hinted_choice_row(
        ui,
        "Linear solver",
        &["Automatic", "Direct", "Krylov"],
        &mut method,
        KRYLOV_ABOVE,
    );
    setup.linear_method = match method {
        1 => Method::Direct,
        2 => Method::Krylov,
        _ => Method::Auto,
    };
    input_row_enabled(
        ui,
        "Krylov restart vectors",
        &mut setup.krylov_restart,
        setup.linear_method != Method::Direct,
    );
    input_row_enabled(
        ui,
        "Krylov restart cycles",
        &mut setup.krylov_cycles,
        setup.linear_method != Method::Direct,
    );
    hinted_input_row(
        ui,
        "Relative equation tolerance",
        &mut setup.linear_tolerance,
        "With the absolute tolerances below, qualifies the physical equations for either \
         solver.",
    );
    input_row(
        ui,
        "Absolute current tolerance (A)",
        &mut setup.current_absolute_tolerance,
    );
    input_row(
        ui,
        "Absolute voltage tolerance (V)",
        &mut setup.voltage_absolute_tolerance,
    );
}

/// Render the QPSP offsets, ports, sidebands and numerical controls. The
/// ports are the ones placed on the schematic, so the QPSS orbit carries
/// their terminations; the form picks among them by number.
pub(super) fn sparameter_fields(
    ui: &mut Ui,
    setup: &mut QuasiPeriodicSParameterDraft,
    placed_rf_ports: &[PlacedRfPort],
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    hinted_name_input_row(
        ui,
        "Explicit offsets (Hz, optional)",
        &mut setup.explicit_offsets,
        "In increasing order; blank sweeps the range below. A wave at sideband k has the \
         frequency offset + k\u{b7}tones.",
    );
    ui.add_enabled_ui(setup.explicit_offsets.trim().is_empty(), |ui| {
        frequency_sweep_fields(ui, &mut setup.sweep, policy, locale);
    });
    placed_port_row(ui, "Ports", &mut setup.ports, placed_rf_ports);
    let mut sidebands = match setup.sideband_selection {
        QpspSidebandSelection::Zero => 0,
        QpspSidebandSelection::Listed => 1,
        QpspSidebandSelection::All => 2,
    };
    hinted_choice_row(
        ui,
        "Sidebands",
        &[
            "Zero sideband",
            "Listed sidebands",
            "Every retained sideband",
        ],
        &mut sidebands,
        "Every reported sideband is scattered to every other, at every port.",
    );
    setup.sideband_selection = match sidebands {
        1 => QpspSidebandSelection::Listed,
        2 => QpspSidebandSelection::All,
        _ => QpspSidebandSelection::Zero,
    };
    if setup.sideband_selection == QpspSidebandSelection::Listed {
        hinted_transfer_list(
            ui,
            "Sidebands, one per line",
            Some(TUPLE),
            &mut setup.lattices,
        );
    }
    super::periodic_network::port_noise_rows(
        ui,
        &mut setup.mixed_mode,
        &mut setup.noise_parameters,
        &mut setup.noise,
        Some(TUPLE),
        policy,
        locale,
    );
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod as Method;
    let mut method = match setup.linear_method {
        Method::Auto => 0,
        Method::Direct => 1,
        Method::Krylov => 2,
    };
    hinted_choice_row(
        ui,
        "Linear solver",
        &["Automatic", "Direct", "Krylov"],
        &mut method,
        &format!(
            "{KRYLOV_ABOVE} Every port and sideband at one offset is solved against one \
             factored matrix."
        ),
    );
    setup.linear_method = match method {
        1 => Method::Direct,
        2 => Method::Krylov,
        _ => Method::Auto,
    };
    input_row_enabled(
        ui,
        "Krylov restart vectors",
        &mut setup.krylov_restart,
        setup.linear_method != Method::Direct,
    );
    input_row_enabled(
        ui,
        "Krylov restart cycles",
        &mut setup.krylov_cycles,
        setup.linear_method != Method::Direct,
    );
    hinted_input_row(
        ui,
        "Relative equation tolerance",
        &mut setup.linear_tolerance,
        "With the absolute tolerances below, qualifies the physical equations for either \
         solver.",
    );
    input_row(
        ui,
        "Absolute current tolerance (A)",
        &mut setup.current_absolute_tolerance,
    );
    input_row(
        ui,
        "Absolute voltage tolerance (V)",
        &mut setup.voltage_absolute_tolerance,
    );
}

/// Render the QP noise fields.
pub(super) fn noise_fields(
    ui: &mut Ui,
    setup: &mut QuasiPeriodicNoiseDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    noise::fields(ui, setup, names, policy, locale);
}

/// Render all QPXF sweep, source, observation, lattice and numerical controls.
pub(super) fn transfer_fields(
    ui: &mut Ui,
    setup: &mut QuasiPeriodicTransferDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    use crate::simulation::plan::{
        QpxfSidebandSelection as Sidebands, QpxfSourceSelection as Sources,
    };
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod as Method;
    use rspice_core::engine::QpxfFrequencyAxis as Axis;
    let mut axis = usize::from(setup.frequency_axis == Axis::Offset);
    choice_row(
        ui,
        "Sweep frequencies",
        &["Physical output", "Offset from tone lattice"],
        &mut axis,
    );
    setup.frequency_axis = if axis == 0 {
        Axis::Output
    } else {
        Axis::Offset
    };
    hinted_name_input_row(
        ui,
        "Explicit frequencies (Hz, optional)",
        &mut setup.explicit_frequencies,
        "In increasing order; blank sweeps the range below. A list or a linear sweep \
         takes zero and negative frequencies; a logarithmic sweep takes positive ones only.",
    );
    ui.add_enabled_ui(setup.explicit_frequencies.trim().is_empty(), |ui| {
        frequency_sweep_fields(ui, &mut setup.sweep, policy, locale)
    });
    let mut source = match setup.source_selection {
        Sources::Single => 0,
        Sources::Named => 1,
        Sources::AllIndependent => 2,
    };
    hinted_choice_row(
        ui,
        "Input sources",
        &["One source", "Selected sources", "All independent sources"],
        &mut source,
        "Each transfer is per unit voltage or current at its source; the source's AC \
         magnitude and phase do not scale it.",
    );
    setup.source_selection = match source {
        1 => Sources::Named,
        2 => Sources::AllIndependent,
        _ => Sources::Single,
    };
    match setup.source_selection {
        Sources::Single => {
            design_name_row(
                ui,
                "Input source",
                DesignNameKind::Source,
                false,
                &mut setup.input_source,
                names,
            );
        }
        Sources::Named => {
            design_name_set_row(
                ui,
                "Selected sources",
                DesignNameKind::Source,
                &mut setup.input_sources,
                names,
            );
        }
        Sources::AllIndependent => {}
    }
    let mut output = usize::from(setup.current_output);
    choice_row(
        ui,
        "Output quantity",
        &["Voltage", "Branch current"],
        &mut output,
    );
    setup.current_output = output == 1;
    if setup.current_output {
        hinted_design_name_row(
            ui,
            "Current branch",
            Some(CURRENT_BRANCH),
            DesignNameKind::Instance,
            false,
            &mut setup.output_branch,
            names,
        );
    } else {
        design_name_row(
            ui,
            "Output",
            DesignNameKind::Net,
            false,
            &mut setup.output_node,
            names,
        );
        design_name_row(
            ui,
            "Reference node",
            DesignNameKind::Net,
            false,
            &mut setup.output_ref,
            names,
        );
    }
    let mut sidebands = match setup.sideband_selection {
        Sidebands::Single => 0,
        Sidebands::Explicit => 1,
        Sidebands::MaxOrders => 2,
        Sidebands::AllRetained => 3,
    };
    hinted_choice_row(
        ui,
        "Input sidebands",
        &[
            "One tuple",
            "Selected tuples",
            "Per-tone maximum orders",
            "All retained tuples",
        ],
        &mut sidebands,
        "Input frequency = output frequency + (input tuple \u{2212} output tuple)\u{b7}tones. \
         Tuples and order limits must fit the selected QPSS lattice.",
    );
    setup.sideband_selection = match sidebands {
        1 => Sidebands::Explicit,
        2 => Sidebands::MaxOrders,
        3 => Sidebands::AllRetained,
        _ => Sidebands::Single,
    };
    match setup.sideband_selection {
        Sidebands::Single => {
            drafts::expect_list(ui);
            input_row(ui, "Input tuple", &mut setup.input_lattice);
        }
        Sidebands::Explicit => {
            transfer_list(ui, "Input tuples, one per line", &mut setup.input_lattices);
        }
        Sidebands::MaxOrders => {
            drafts::expect_list(ui);
            input_row(ui, "Maximum order per tone", &mut setup.max_orders);
        }
        Sidebands::AllRetained => {}
    }
    drafts::expect_list(ui);
    hinted_input_row(ui, "Output tuple", &mut setup.output_lattice, TUPLE);
    hinted_switch_row(
        ui,
        "Group delay",
        &mut setup.group_delay,
        "The phase's derivative, sampled across the sweep: use enough points to resolve \
         each phase rotation. A zero or faint transfer, or an ambiguous phase step, leaves \
         the delay undefined there.",
    );
    input_row_enabled(
        ui,
        "Group-delay magnitude floor",
        &mut setup.group_delay_magnitude_floor,
        setup.group_delay,
    );
    let mut method = match setup.linear_method {
        Method::Auto => 0,
        Method::Direct => 1,
        Method::Krylov => 2,
    };
    hinted_choice_row(
        ui,
        "Linear solver",
        &["Automatic", "Direct", "Krylov"],
        &mut method,
        KRYLOV_ABOVE,
    );
    setup.linear_method = match method {
        1 => Method::Direct,
        2 => Method::Krylov,
        _ => Method::Auto,
    };
    input_row_enabled(
        ui,
        "Krylov restart vectors",
        &mut setup.krylov_restart,
        setup.linear_method != Method::Direct,
    );
    input_row_enabled(
        ui,
        "Krylov restart cycles",
        &mut setup.krylov_cycles,
        setup.linear_method != Method::Direct,
    );
    hinted_input_row(
        ui,
        "Relative adjoint tolerance",
        &mut setup.linear_tolerance,
        ADJOINT_TOLERANCE,
    );
}

/// What the Linear solver's Automatic does.
const KRYLOV_ABOVE: &str = "Automatic uses Krylov above 512 coupled coordinates, and Direct below.";

/// What the relative adjoint tolerance qualifies.
const ADJOINT_TOLERANCE: &str = "Qualifies the adjoint equations for either solver.";

/// How a tuple is written.
const TUPLE: &str = "One signed integer per QPSS tone, separated by commas.";

/// Which branches a current output reads.
const CURRENT_BRANCH: &str = "A voltage source, current probe, inductor or another branch \
                              whose current QPSS keeps. To read a branch without one, place a \
                              current probe on it before QPSS runs.";

fn transfer_list(ui: &mut Ui, label: &str, value: &mut String) {
    hinted_transfer_list(ui, label, None, value);
}

/// A list of tuples or names, one per line, whose hover says how they are
/// written.
fn hinted_transfer_list(ui: &mut Ui, label: &str, hint: Option<&str>, value: &mut String) {
    full_width_field(ui, label, hint, 76.0, |ui| {
        crate::workbench::surfaces::simulate::drafts::text_field(ui, label, |ui| {
            ui.add_sized(
                [ui.available_width(), 76.0],
                egui::TextEdit::multiline(value)
                    .code_editor()
                    .font(crate::ui::theme::field_mono())
                    .desired_rows(3),
            )
        })
    });
}
