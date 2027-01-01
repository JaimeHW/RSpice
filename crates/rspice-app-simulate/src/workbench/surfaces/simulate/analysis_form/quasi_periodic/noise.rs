//! Complete noise measurements and numerical controls, including multiple outputs.
use super::*;
use crate::simulation::plan::{
    QpnoiseLatticeSelection as Lattice, QpnoiseOutputDraft, QpnoiseSourceSelection as Sources,
};
use crate::workbench::surfaces::simulate::drafts;
use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod as Method;
use rspice_core::engine::{QpnoiseFrequencyAxis as Axis, QpnoiseIntegrationMethod as Integration};
use rspice_simulation_contract::design_names::DesignNameKind;
pub(super) fn fields(
    ui: &mut Ui,
    s: &mut QuasiPeriodicNoiseDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    let mut axis = usize::from(s.frequency_axis == Axis::Offset);
    choice_row(
        ui,
        "Sweep frequencies",
        &[
            "Physical first-output frequency",
            "Offset from tone lattice",
        ],
        &mut axis,
    );
    s.frequency_axis = if axis == 0 {
        Axis::Output
    } else {
        Axis::Offset
    };
    hinted_name_input_row(
        ui,
        "Explicit frequencies (Hz, optional)",
        &mut s.explicit_frequencies,
        "A list or a linear sweep takes signed frequencies. The other outputs share the \
         same offset; integration reads each output's physical band, from zero up.",
    );
    ui.add_enabled_ui(s.explicit_frequencies.trim().is_empty(), |ui| {
        frequency_sweep_fields(ui, &mut s.sweep, policy, locale)
    });
    observation_fields(
        ui,
        &mut s.current_output,
        &mut s.output_node,
        &mut s.output_ref,
        &mut s.output_branch,
        &mut s.output_lattice,
        names,
    );
    let mut remove = None;
    for (index, output) in s.additional_outputs.iter_mut().enumerate() {
        ui.push_id(("qpnoise-output", index), |ui| {
            ui.separator();
            if sub_header_removable(ui, &format!("Output {}", index + 2)) {
                remove = Some(index);
            }
            observation_fields(
                ui,
                &mut output.current,
                &mut output.node,
                &mut output.reference,
                &mut output.branch,
                &mut output.lattice,
                names,
            );
        });
    }
    if let Some(index) = remove {
        s.additional_outputs.remove(index);
    }
    if action_line(ui, "+ Add noise output") {
        s.additional_outputs.push(QpnoiseOutputDraft {
            lattice: s.output_lattice.clone(),
            ..Default::default()
        });
    }
    hinted_switch_row(
        ui,
        "Input-referred noise",
        &mut s.input_referral,
        "Refers the noise to a unit input voltage or current. Where the transfer is zero \
         the referred value is unavailable; the output noise stands.",
    );
    if s.input_referral {
        design_name_row(
            ui,
            "Input source",
            DesignNameKind::Source,
            false,
            &mut s.input_source,
            names,
        );
        drafts::expect_list(ui);
        hinted_input_row(ui, "Input signal tuple", &mut s.input_lattice, TUPLE);
    }
    let mut lattice = match s.lattice_selection {
        Lattice::AllRetained => 0,
        Lattice::Range => 1,
        Lattice::MaxOrders => 2,
        Lattice::Explicit => 3,
    };
    choice_row(
        ui,
        "Noise input tuples",
        &[
            "All retained",
            "Signed ranges per tone",
            "Maximum orders per tone",
            "Selected tuples",
        ],
        &mut lattice,
    );
    s.lattice_selection = match lattice {
        1 => Lattice::Range,
        2 => Lattice::MaxOrders,
        3 => Lattice::Explicit,
        _ => Lattice::AllRetained,
    };
    match s.lattice_selection {
        Lattice::AllRetained => {}
        Lattice::Range => {
            name_input_row(ui, "Ranges (min:max per tone)", &mut s.lattice_products);
        }
        Lattice::MaxOrders => {
            name_input_row(ui, "Maximum orders", &mut s.max_orders);
        }
        Lattice::Explicit => {
            transfer_list(ui, "Noise tuples, one per line", &mut s.explicit_lattices)
        }
    }
    let mut selection = match s.source_selection {
        Sources::All => 0,
        Sources::Only => 1,
        Sources::Except => 2,
    };
    choice_row(
        ui,
        "Noise mechanisms",
        &[
            "All physical mechanisms",
            "Include named mechanisms",
            "Exclude named mechanisms",
        ],
        &mut selection,
    );
    s.source_selection = match selection {
        1 => Sources::Only,
        2 => Sources::Except,
        _ => Sources::All,
    };
    if s.source_selection != Sources::All {
        hinted_transfer_list(
            ui,
            "Mechanism names, one per line",
            Some(
                "Whole contributor names, such as Rs thermal. The choice changes which noise \
                 is counted, not the QPSS bias or the circuit.",
            ),
            &mut s.source_names,
        );
    }
    hinted_switch_row(
        ui,
        "Integrated noise",
        &mut s.integrated_noise,
        AUTONOMOUS_INTEGRATION,
    );
    if s.integrated_noise {
        let mut method = usize::from(s.integration_method == Integration::LogLog);
        choice_row(
            ui,
            "PSD interpolation",
            &["Linear", "Log-log power law"],
            &mut method,
        );
        s.integration_method = if method == 0 {
            Integration::Linear
        } else {
            Integration::LogLog
        };
        for (label, limit) in [
            ("Band start (Hz, optional)", &mut s.band_start),
            ("Band stop (Hz, optional)", &mut s.band_stop),
        ] {
            hinted_input_row(
                ui,
                label,
                limit,
                "Both blank integrate the whole sweep, which must cover the band. An \
                 undefined sample is never bridged; log-log interpolation is linear at zero \
                 frequency or density.",
            );
        }
    }
    hinted_switch_row(
        ui,
        "Rank noise contributors",
        &mut s.contributor_ranking,
        AUTONOMOUS_INTEGRATION,
    );
    hinted_switch_row(
        ui,
        "Noise figure",
        &mut s.noise_figure,
        "Refers the input to an ideal voltage source with its physical series resistor.",
    );
    if s.noise_figure {
        design_name_row(
            ui,
            "Series source resistor",
            DesignNameKind::Resistor,
            false,
            &mut s.source_resistor,
            names,
        );
        quantity_input_row(
            ui,
            "Reference temperature (K)",
            &mut s.reference_temperature,
            StatedUnit::of("K"),
            policy,
            locale,
        );
        hinted_transfer_list(
            ui,
            "Reference tuples (optional, one per line)",
            Some(
                "Blank refers to the signal's single sideband; list the signal and image \
                 tuples for a summed reference. The selected noise tuples must include them.",
            ),
            &mut s.reference_lattices,
        );
    }
    let mut method = match s.linear_method {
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
    s.linear_method = match method {
        1 => Method::Direct,
        2 => Method::Krylov,
        _ => Method::Auto,
    };
    input_row_enabled(
        ui,
        "Krylov restart vectors",
        &mut s.krylov_restart,
        s.linear_method != Method::Direct,
    );
    input_row_enabled(
        ui,
        "Krylov restart cycles",
        &mut s.krylov_cycles,
        s.linear_method != Method::Direct,
    );
    hinted_input_row(
        ui,
        "Relative adjoint tolerance",
        &mut s.linear_tolerance,
        ADJOINT_TOLERANCE,
    );
}

/// What integrating an autonomous oscillator's noise must keep clear of.
const AUTONOMOUS_INTEGRATION: &str = "For an autonomous oscillator, keep the samples on one \
                                      side of each spectral line: integrating across a \
                                      free-phase pole is undefined.";
fn observation_fields(
    ui: &mut Ui,
    current: &mut bool,
    node: &mut String,
    reference: &mut String,
    branch: &mut String,
    lattice: &mut String,
    names: FormNames<'_>,
) {
    let mut quantity = usize::from(*current);
    choice_row(
        ui,
        "Output quantity",
        &["Voltage", "Branch current"],
        &mut quantity,
    );
    *current = quantity == 1;
    if *current {
        hinted_design_name_row(
            ui,
            "Current branch",
            Some(CURRENT_BRANCH),
            DesignNameKind::Instance,
            false,
            branch,
            names,
        );
    } else {
        design_name_row(ui, "Output", DesignNameKind::Net, false, node, names);
        design_name_row(
            ui,
            "Reference node",
            DesignNameKind::Net,
            false,
            reference,
            names,
        );
    }
    drafts::expect_list(ui);
    hinted_input_row(
        ui,
        "Output tuple",
        lattice,
        "One signed integer per QPSS tone. Voltage and branch-current outputs keep their \
         mutual noise correlations.",
    );
}
