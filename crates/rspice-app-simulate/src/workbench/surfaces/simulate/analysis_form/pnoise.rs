//! The periodic noise form: the offset band, the two ends of the measurement,
//! and what the result is referred to.

use egui::Ui;

use rspice_simulation_contract::design_names::DesignNameKind;

use crate::quantity::QuantityInputKind;
use crate::simulation::dialog::PnoiseDialogState;

use super::{
    FormNames, QuantityPresentationPolicy, SWEEP_KINDS, UiNumberLocale, choice_row,
    design_name_row, design_name_row_enabled, input_row, quantity_input_row,
    sweep_point_field_label, switch_row,
};

/// Render the periodic noise fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut PnoiseDialogState,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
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
    let referred = setup.noise_ref_idx == 1;
    design_name_row_enabled(
        ui,
        "Input source",
        DesignNameKind::Source,
        &mut setup.input_source,
        names,
        referred,
    );
    ui.add_enabled_ui(referred, |ui| {
        input_row(ui, "Input sideband", &mut setup.input_sideband);
    });
    ui.add_enabled_ui(
        setup.noise_ref_idx != 2 && setup.sampling.mode_idx == 0,
        |ui| {
            input_row(ui, "Output sideband", &mut setup.output_sideband);
        },
    );
    ui.add_enabled_ui(setup.noise_ref_idx != 2, |ui| {
        input_row(ui, "Max sideband", &mut setup.max_sideband);
    }).response.on_hover_text("Driven noise truncates frequency-conversion sidebands. Phase noise integrates the PPV over the retained autonomous PSS time grid; configure that grid on the carrier.");
    choice_row(
        ui,
        "Refer to",
        &["output", "input", "phase"],
        &mut setup.noise_ref_idx,
    );
    ui.add_enabled_ui(setup.noise_ref_idx != 2, |ui| {
        choice_row(
            ui,
            "Sampling",
            &[
                "sideband spectrum",
                "fixed phase",
                "edge timing",
                "edge-to-edge delay",
            ],
            &mut setup.sampling.mode_idx,
        );
        match setup.sampling.mode_idx {
            1 => {
                input_row(ui, "Sample phase (deg)", &mut setup.sampling.phase);
            }
            2 | 3 => {
                edge_fields(ui, &mut setup.sampling.edge, false);
                if setup.sampling.mode_idx == 3 {
                    design_name_row(
                        ui,
                        "Reference signal",
                        DesignNameKind::Net,
                        false,
                        &mut setup.sampling.reference_node,
                        names,
                    );
                    design_name_row(
                        ui,
                        "Reference return",
                        DesignNameKind::Net,
                        false,
                        &mut setup.sampling.reference_ref,
                        names,
                    );
                    edge_fields(ui, &mut setup.sampling.reference_edge, true);
                    input_row(ui, "Added periods", &mut setup.sampling.periods);
                }
            }
            _ => (),
        }
    });
    ui.scope(|ui| { switch_row(ui, "Integrated noise", &mut setup.integrated_noise); }).response
        .on_hover_text("Edge and delay modes retain timing jitter in seconds. Phase noise retains RMS phase error and timing jitter. Voltage sampling retains voltage RMS; input-referred RMS follows the selected source's units.");
    switch_row(ui, "Noise summary", &mut setup.noise_summary);
}

fn edge_fields(
    ui: &mut Ui,
    edge: &mut rspice_simulation_contract::pnoise_draft::sampling::EdgeDraft,
    reference: bool,
) {
    let prefix = if reference { "Ref " } else { "" };
    input_row(ui, &format!("{prefix}threshold (V)"), &mut edge.threshold);
    choice_row(
        ui,
        &format!("{prefix}direction"),
        &["rising", "falling", "either"],
        &mut edge.direction_idx,
    );
    input_row(ui, &format!("{prefix}occurrence"), &mut edge.occurrence);
    input_row(
        ui,
        &format!("{prefix}phase tolerance (deg)"),
        &mut edge.phase_tolerance,
    );
    input_row(
        ui,
        &format!("{prefix}minimum slew (V/s)"),
        &mut edge.minimum_slew,
    );
}
