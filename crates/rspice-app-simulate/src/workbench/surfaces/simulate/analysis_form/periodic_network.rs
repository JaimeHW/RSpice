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
use rspice_simulation_contract::periodic_network_draft::PeriodicNetworkNoiseDraft;

use crate::quantity::StatedUnit;
use crate::simulation::plan::{HbNoiseDraft, NetworkPortDraft, PeriodicNetworkDraft};

use super::{
    FormNames, QuantityPresentationPolicy, UiNumberLocale, action_line, design_name_row,
    frequency_sweep_fields, hinted_input_row, input_row, name_input_row, quantity_input_row,
    sub_header, sub_header_removable, switch_row,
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
    port_noise_rows(
        ui,
        &mut setup.mixed_mode,
        &mut setup.noise_parameters,
        &mut setup.noise,
        None,
        policy,
        locale,
    );
    let port_count = setup.ports.len();
    let mut remove = None;
    for (index, port) in setup.ports.iter_mut().enumerate() {
        ui.push_id(("network-port", index), |ui| {
            if network_port_fields(ui, index, port, port_count > 1, names) {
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

/// The mixed-mode and port-noise rows PSP, HBSP and QPSP share, in one order
/// and one set of words. A QPSP's sidebands are lattice vectors, which
/// `sideband_hint` states on each sideband row.
pub(super) fn port_noise_rows(
    ui: &mut Ui,
    mixed_mode: &mut bool,
    noise_correlations: &mut bool,
    noise: &mut PeriodicNetworkNoiseDraft,
    sideband_hint: Option<&str>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    switch_row(ui, "Mixed-mode matrix", mixed_mode);
    switch_row(ui, "Noise correlations", noise_correlations);
    if !*noise_correlations {
        return;
    }
    switch_row(ui, "Noise parameters", &mut noise.report_parameters);
    if !noise.report_parameters {
        return;
    }
    let sideband_row = |ui: &mut Ui, label: &str, value: &mut String| match sideband_hint {
        Some(hint) => hinted_input_row(ui, label, value, hint),
        None => input_row(ui, label, value),
    };
    name_input_row(ui, "Noise input port", &mut noise.input_port);
    name_input_row(ui, "Noise output port", &mut noise.output_port);
    sideband_row(ui, "Noise input sideband", &mut noise.input_sideband);
    sideband_row(ui, "Noise output sideband", &mut noise.output_sideband);
    quantity_input_row(
        ui,
        "Reference temperature (K)",
        &mut noise.reference_temperature,
        StatedUnit::of("K"),
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Unused-channel temperature (K)",
        &mut noise.termination_temperature,
        StatedUnit::of("K"),
        policy,
        locale,
    );
    sideband_row(
        ui,
        "DSB image sideband (optional)",
        &mut noise.image_sideband,
    );
}

/// One port of the scattering network: its two nodes and its reference Z0.
/// Says whether a `removable` one is to be taken away.
pub(super) fn network_port_fields(
    ui: &mut Ui,
    index: usize,
    port: &mut NetworkPortDraft,
    removable: bool,
    names: FormNames<'_>,
) -> bool {
    let removed = port_header(ui, index, removable);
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
    removed
}

/// The header of port `index` of a list of ports. Says whether a `removable`
/// one is to be taken away.
pub(super) fn port_header(ui: &mut Ui, index: usize, removable: bool) -> bool {
    let title = format!("Port {}", index + 1);
    if removable {
        sub_header_removable(ui, &title)
    } else {
        sub_header(ui, &title);
        false
    }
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
        design_name_row(
            ui,
            "Source resistor",
            DesignNameKind::Resistor,
            false,
            &mut setup.source_resistor,
            names,
        );
        quantity_input_row(
            ui,
            "Reference temperature (K)",
            &mut setup.reference_temperature,
            StatedUnit::of("K"),
            policy,
            locale,
        );
    }
    switch_row(ui, "Contributor ranking", &mut setup.contributor_ranking);
}
