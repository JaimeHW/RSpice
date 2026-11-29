//! The periodic small-signal network forms: PSP, HBSP and HB noise.
//!
//! PSP and HBSP are one form. Both drive a periodic operating point with a
//! small signal and report a scattering matrix over the sidebands; the only
//! difference between them is which periodic solve produced the point, which
//! the analysis kind already says. HB noise measures that same periodic point
//! instead of scattering off it, so it keeps rows of its own while sharing
//! the family's frequency axis.

use egui::Ui;

use rspice_simulation_contract::design_names::DesignNameKind;

use crate::simulation::plan::{HbNoiseDraft, NetworkPortDraft, PeriodicNetworkDraft};

use super::{
    FormNames, QuantityPresentationPolicy, UiNumberLocale, action_line, design_name_row,
    frequency_sweep_fields, input_row, name_input_row, sub_header, switch_row,
};

/// Render the scattering fields PSP and HBSP share.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut PeriodicNetworkDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    frequency_sweep_fields(ui, &mut setup.sweep, policy, locale);
    input_row(ui, "Max sideband", &mut setup.max_sideband);
    input_row(ui, "Relative tolerance", &mut setup.reltol);
    input_row(ui, "Absolute tolerance", &mut setup.abstol);
    switch_row(ui, "Mixed-mode matrix", &mut setup.mixed_mode);
    switch_row(ui, "Noise correlations", &mut setup.noise_parameters);
    if setup.noise_parameters {
        switch_row(ui, "Noise parameters", &mut setup.noise.report_parameters);
        if setup.noise.report_parameters {
            name_input_row(ui, "Noise input port", &mut setup.noise.input_port);
            name_input_row(ui, "Noise output port", &mut setup.noise.output_port);
            input_row(ui, "Noise input sideband", &mut setup.noise.input_sideband);
            input_row(
                ui,
                "Noise output sideband",
                &mut setup.noise.output_sideband,
            );
            input_row(
                ui,
                "Reference temperature (K)",
                &mut setup.noise.reference_temperature,
            );
            input_row(
                ui,
                "Unused-channel temperature (K)",
                &mut setup.noise.termination_temperature,
            );
            input_row(
                ui,
                "DSB image sideband (optional)",
                &mut setup.noise.image_sideband,
            );
        }
    }
    let port_count = setup.ports.len();
    let mut remove = None;
    for (index, port) in setup.ports.iter_mut().enumerate() {
        ui.push_id(("network-port", index), |ui| {
            network_port_fields(ui, index, port, names);
            if port_count > 1 && action_line(ui, "Remove port") {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        setup.ports.remove(index);
    }
    if action_line(ui, "+ Add port") {
        setup.ports.push(NetworkPortDraft::default());
    }
}

/// One port of the scattering network: its two nodes and its reference Z0.
pub(super) fn network_port_fields(
    ui: &mut Ui,
    index: usize,
    port: &mut NetworkPortDraft,
    names: FormNames<'_>,
) {
    sub_header(ui, &format!("Port {}", index + 1));
    design_name_row(
        ui,
        "Node +",
        DesignNameKind::Net,
        false,
        &mut port.node_pos,
        names,
    );
    design_name_row(
        ui,
        "Node −",
        DesignNameKind::Net,
        false,
        &mut port.node_neg,
        names,
    );
    input_row(ui, "Reference Z0", &mut port.z0);
}

/// Render the HB noise fields.
pub(super) fn noise_fields(
    ui: &mut Ui,
    setup: &mut HbNoiseDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    frequency_sweep_fields(ui, &mut setup.sweep, policy, locale);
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
    design_name_row(
        ui,
        "Input source",
        DesignNameKind::Source,
        false,
        &mut setup.input_source,
        names,
    );
    input_row(ui, "Input sideband", &mut setup.input_sideband);
    input_row(ui, "Output sideband", &mut setup.output_sideband);
    input_row(ui, "Max sideband", &mut setup.max_sideband);
    switch_row(ui, "Integrated noise", &mut setup.integrated_noise);
    switch_row(ui, "Noise figure", &mut setup.noise_figure);
    if setup.noise_figure {
        input_row(ui, "Source resistor", &mut setup.source_resistor);
        input_row(
            ui,
            "Reference temperature (K)",
            &mut setup.reference_temperature,
        );
    }
    switch_row(ui, "Contributor ranking", &mut setup.contributor_ranking);
}
