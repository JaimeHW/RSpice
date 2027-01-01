//! Per-analysis configuration forms for the Simulate right panel.
//!
//! Each form edits one typed [`AnalysisDraft`] owned by a stable analysis
//! instance. A form says nothing about what its kind *is* — the reader picked
//! the kind — so the only prose here belongs to a field: a constraint that
//! would refuse the run, or a consequence of the current configuration that
//! the controls do not state. Both are painted beside the control they are
//! about. Validation is rendered by the caller.

mod ac;
mod ac_data;
mod ac_mismatch;
mod dc_mismatch;
mod dc_sweep;
mod disto;
mod envelope;
mod fourier;
mod harmonic_balance;
pub(super) use operating_point::bias_files as op_bias_files;
pub(super) use small_signal_at::TransientChoice;
pub(super) use transient::AccuracyFacts;
pub(super) use transient::checkpoint_sources as transient_checkpoint_sources;
pub(super) use transient::noise_block as transient_noise;
pub(super) use transient::window_fields as transient_window;
pub(crate) use wave_files::WaveFileTables;
pub(super) use wave_files::wave_files as transient_wave_files;
mod name_domain;
mod noise;
mod operating_point;
/// Kept a module of its own rather than a branch of [`form`]: an analysis's
/// advanced options are the same fields in the same grid, but which ones an
/// analysis owns is a question about the option catalogue, not about the kind's
/// own parameters. It is `pub(super)` so the route can draw them after the
/// form's own fields; the primitives it draws with stay private here.
pub(super) mod options;
mod pac;
mod periodic_network;
mod pnoise;
mod pole_zero;
mod prerequisites;
mod pss;
mod pxf;
mod quasi_periodic;
mod recorded_fft;
mod rows;
mod s_parameter;
mod sensitivity;
mod small_signal_at;
mod stb;
mod stb_probe;
mod sweep_point_label;
mod transfer_function;
mod transient;
mod variable_sweep;
mod wave_files;

pub(crate) use name_domain::*;
pub(super) use prerequisites::prerequisite_rows;
#[cfg(test)]
pub(super) use prerequisites::uses_field;
pub(crate) use rows::*;
use sweep_point_label::noise_point_field_label;
pub(super) use sweep_point_label::{
    SWEEP_KINDS, SWEEP_POINT_NEUTRAL_LABEL, sweep_point_field_label,
};

use egui::{Align, Layout, Rect, Response, Ui, UiBuilder, vec2};

use super::page_kit;

use crate::quantity::{QuantityPresentationPolicy, StatedUnit, UiNumberLocale};
use crate::simulation::plan::{AnalysisDraft, FrequencySweepDraft};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Button, select, select_mono_with_response, select_with_disabled};
use rspice_simulation::runner::TfRunConfig;
use rspice_ui_kit::panels::{
    property_row_control, property_row_control_columns, section_header, section_header_removable,
    section_header_words,
};

const ENVELOPE_INLINE_CONTROL_GAP: f32 = 6.0;

/// What a form reads from its test beyond its own draft.
#[derive(Debug, Clone, Default)]
pub(super) struct TestFacts {
    /// The draft with the numbers its fields' expressions give, where one
    /// holds any.
    pub(super) worked_out: Option<AnalysisDraft>,
    /// The transient form's Accuracy row.
    pub(super) accuracy: AccuracyFacts,
    /// The test's transients, which a small-signal form's At row offers.
    pub(super) transients: Vec<TransientChoice>,
    /// The folder a run makes for the Touchstone files the S-parameter form
    /// asks for, by example, or why it cannot write them.
    pub(super) touchstone_folder: Option<Result<String, &'static str>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OpContextAvailability {
    pub previous_state: bool,
    pub compatible_previous_state: bool,
    pub soa_violations: bool,
    /// How many node sets the Options page holds: the user node voltages.
    pub node_sets: usize,
    /// Why From run… has nothing to fill them from, when it has not.
    pub from_run: Option<&'static str>,
}

/// Where the operating-point form's From run… was pressed, kept for the
/// editor to open the node sets' picker under it.
pub(super) fn op_from_run_id() -> egui::Id {
    egui::Id::new("workbench.simulate.op.from-run")
}

/// Render the form for `draft`.
pub(super) fn form(
    ui: &mut Ui,
    draft: &mut AnalysisDraft,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
    sources: CircuitSources<'_>,
    // The RF ports the design places, resolved once by the caller. The
    // S-parameter form reads these rather than keeping a copy, so the ports are
    // declared in one place.
    placed_rf_ports: &[crate::simulation::placed_sources::PlacedRfPort],
    // The design's names, which every field naming a net, a part, a source
    // or a loop probe offers and checks against.
    names: FormNames<'_>,
    // What the design deck offers the transfer-function form's two ports, or
    // why it offers nothing. Resolved once per design by the caller, and
    // `None` while the design is being read.
    tf_inference: Option<&Result<TfRunConfig, String>>,
    op_context: OpContextAvailability,
    facts: &TestFacts,
) {
    // Each row keeps its own form gap above it.
    ui.spacing_mut().item_spacing.y = 0.0;
    match draft {
        AnalysisDraft::OperatingPoint(setup) => {
            operating_point::fields(ui, setup, op_context, policy, locale)
        }
        AnalysisDraft::Transient(setup) => {
            let stop = match &facts.worked_out {
                Some(AnalysisDraft::Transient(worked_out)) => worked_out.stop.clone(),
                _ => setup.stop.clone(),
            };
            transient::fields(ui, setup, (&facts.accuracy, &stop), names, policy, locale)
        }
        AnalysisDraft::Ac(setup) => {
            ac::fields(ui, setup, names, policy, locale);
            small_signal_at::rows(ui, &mut setup.at, &facts.transients, None);
        }
        AnalysisDraft::DcSweep(setup) => dc_sweep::fields(ui, setup, names, policy, locale),
        AnalysisDraft::Noise(setup) => {
            noise::fields(ui, setup, names, policy, locale);
            small_signal_at::rows(ui, &mut setup.at, &facts.transients, None);
        }
        AnalysisDraft::PoleZero(setup) => {
            pole_zero::fields(ui, setup, names);
            small_signal_at::rows(ui, &mut setup.at, &facts.transients, None);
        }
        AnalysisDraft::Sensitivity(setup) => {
            sensitivity::fields(ui, setup, names, policy, locale);
            // A DC sensitivity perturbs its own operating point.
            let refusal = (setup.sens_type_idx == 0).then_some(
                "A DC sensitivity runs at its operating point. Choose AC to run at transient \
                 times.",
            );
            small_signal_at::rows(ui, &mut setup.at, &facts.transients, refusal);
        }
        AnalysisDraft::Pss(setup) => pss::fields(ui, setup, sources, names, policy, locale),
        AnalysisDraft::Stb(setup) => stb::fields(ui, setup, names, policy, locale),
        AnalysisDraft::Hbstb(setup) | AnalysisDraft::Pstb(setup) => {
            stb::periodic_fields(ui, setup, names, policy, locale)
        }
        AnalysisDraft::HarmonicBalance(setup) => {
            harmonic_balance::fields(ui, setup, names, policy, locale)
        }
        AnalysisDraft::SParameter(setup) => s_parameter::fields(
            ui,
            setup,
            placed_rf_ports,
            facts.touchstone_folder.as_ref(),
            names,
            policy,
            locale,
        ),
        AnalysisDraft::Pac(setup) | AnalysisDraft::Hbac(setup) => {
            pac::fields(ui, setup, names, policy, locale);
        }
        AnalysisDraft::Pnoise(setup) => pnoise::fields(ui, setup, names, policy, locale),
        AnalysisDraft::Pxf(setup) => pxf::fields(ui, setup, names, policy, locale),
        AnalysisDraft::TransferFunction(setup) => {
            transfer_function::fields(ui, setup, names, tf_inference, policy, locale)
        }
        AnalysisDraft::Envelope(setup) => {
            envelope::fields(ui, setup, sources, names, policy, locale)
        }
        AnalysisDraft::Fourier(setup) => fourier::fields(ui, setup, names, policy, locale),
        AnalysisDraft::Disto(setup) => disto::fields(ui, setup, policy, locale),
        AnalysisDraft::Qpss(setup) => quasi_periodic::shooting_fields(ui, setup, names),
        AnalysisDraft::Hbsp(setup) => periodic_network::fields(ui, setup, names, policy, locale),
        AnalysisDraft::Hbnoise(setup) => {
            periodic_network::noise_fields(ui, setup, names, policy, locale)
        }
        AnalysisDraft::Psp(setup) => periodic_network::fields(ui, setup, names, policy, locale),
        AnalysisDraft::Qpac(setup) => quasi_periodic::ac_fields(ui, setup, names, policy, locale),
        AnalysisDraft::Qpnoise(setup) => {
            quasi_periodic::noise_fields(ui, setup, names, policy, locale)
        }
        AnalysisDraft::Qpxf(setup) => {
            quasi_periodic::transfer_fields(ui, setup, names, policy, locale)
        }
        AnalysisDraft::Qpsp(setup) => {
            quasi_periodic::sparameter_fields(ui, setup, placed_rf_ports, policy, locale)
        }
        AnalysisDraft::DcMismatch(setup) => dc_mismatch::fields(ui, setup, names),
        AnalysisDraft::AcMismatch(setup) => ac_mismatch::fields(ui, setup, names, policy, locale),
        AnalysisDraft::AcData(setup) => {
            let worked_out = match &facts.worked_out {
                Some(AnalysisDraft::AcData(worked_out)) => Some(worked_out),
                _ => None,
            };
            ac_data::fields(ui, setup, worked_out);
        }
        AnalysisDraft::Fft(setup) => recorded_fft::fields(ui, setup, names, policy, locale),
    }
}

#[cfg(test)]
mod tests;
