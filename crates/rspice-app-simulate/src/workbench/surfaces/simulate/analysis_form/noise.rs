//! The noise form: the frequency axis, the two ends of the measurement, and
//! how much of the contribution breakdown is retained.
//!
//! The sweep row holds two controls, because an explicit frequency list is an
//! axis in its own right and a retained list has to stay readable while a
//! graded sweep is selected. Output and input name a node and a source of the
//! design, typed, picked from every one the design holds, or picked on the
//! schematic: a name the design does not hold is a run that fails, so the
//! field says so before it is run.

use egui::Ui;

use crate::quantity::StatedUnit;
use crate::simulation::config::{NoiseContributionDetail, NoiseIntegrationMode, NoiseSweepType};
use crate::simulation::plan::NoiseDraft;
use crate::workbench::surfaces::simulate::drafts;

use rspice_simulation_contract::design_names::DesignNameKind;

use super::{
    ENVELOPE_INLINE_CONTROL_GAP, FormNames, QuantityPresentationPolicy, SWEEP_KINDS,
    SWEEP_POINT_NEUTRAL_LABEL, UiNumberLocale, choice_row, design_name_row, field_cell,
    input_row_enabled, mono_input, noise_point_field_label, noise_sweep_control_widths,
    quantity_input_row_enabled, select_mono_with_response, variable_sweep,
};

pub(super) const NOISE_FIELD_LABELS: [&str; 8] = [
    "Spacing",
    // The point field names its own units, so the frozen entry is the ungraded
    // spelling and the rendered one re-resolves. See
    // `the_sweep_point_label_names_what_a_point_is_in_each_mode`.
    SWEEP_POINT_NEUTRAL_LABEL,
    "Start",
    "Stop",
    "Output",
    "Input source",
    "Contribution detail",
    "Integrated noise",
];

/// The noise form's spacings, in `NoiseSweepType`'s order: the graded ones
/// in the words every frequency sweep uses, then the explicit list.
pub(super) const NOISE_SWEEP_CHOICES: [&str; 4] =
    [SWEEP_KINDS[0], SWEEP_KINDS[1], SWEEP_KINDS[2], "List"];

pub(super) const NOISE_CONTRIBUTION_CHOICES: [&str; 4] = NoiseContributionDetail::OPTIONS;

pub(super) const NOISE_INTEGRATION_CHOICES: [&str; 3] = NoiseIntegrationMode::OPTIONS;

pub(super) fn noise_enum_choice_row(
    ui: &mut Ui,
    label: &str,
    options: &[&str],
    selected: usize,
) -> Option<usize> {
    let mut next = selected;
    choice_row(ui, label, options, &mut next).then_some(next)
}

pub(super) fn noise_sweep_control(
    ui: &mut Ui,
    sweep: &mut NoiseSweepType,
    explicit_frequencies: &mut String,
) {
    ui.spacing_mut().item_spacing.x = ENVELOPE_INLINE_CONTROL_GAP;
    let selected = sweep.selection_index();
    let current = selected
        .and_then(|index| NOISE_SWEEP_CHOICES.get(index))
        .copied()
        .unwrap_or("Choose one");
    let options = NOISE_SWEEP_CHOICES.map(str::to_owned);
    let width = ui.available_width();
    let explicit = matches!(sweep, NoiseSweepType::ExplicitFrequencyList);
    let (selector_width, editor_width) = noise_sweep_control_widths(width);
    let salt = format!("analysis-noise-sweep-{}", ui.id().value());
    if let Some(index) = select_mono_with_response(
        ui,
        &salt,
        NOISE_FIELD_LABELS[0],
        current,
        &options,
        selector_width,
    )
    .picked
    {
        *sweep = NoiseSweepType::from_selection_index(index);
    }
    ui.add_enabled_ui(explicit, |ui| {
        drafts::expect_list(ui);
        mono_input(
            ui,
            NOISE_FIELD_LABELS[0],
            explicit_frequencies,
            editor_width,
        )
        .on_hover_text(if explicit {
            "Comma- or space-separated frequencies in Hz"
        } else {
            "Choose List to type the frequencies"
        });
    });
}

/// The sweep row: the graded axis, and the explicit list beside it.
pub(super) fn noise_sweep_row(
    ui: &mut Ui,
    sweep: &mut NoiseSweepType,
    explicit_frequencies: &mut String,
) {
    field_cell(ui, NOISE_FIELD_LABELS[0], None, |ui| {
        ui.horizontal(|ui| noise_sweep_control(ui, sweep, explicit_frequencies));
    });
}

/// Render the noise fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut NoiseDraft,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    let over_frequency = variable_sweep::rows(ui, &mut setup.over, names, policy, locale);
    if over_frequency {
        noise_sweep_row(ui, &mut setup.sweep, &mut setup.explicit_frequencies);
        let fixed_grid = !matches!(setup.sweep, NoiseSweepType::ExplicitFrequencyList);
        input_row_enabled(
            ui,
            noise_point_field_label(setup.sweep),
            &mut setup.points,
            fixed_grid,
        );
        quantity_input_row_enabled(
            ui,
            NOISE_FIELD_LABELS[2],
            &mut setup.fstart,
            StatedUnit::of("Hz"),
            policy,
            locale,
            fixed_grid,
        );
        quantity_input_row_enabled(
            ui,
            NOISE_FIELD_LABELS[3],
            &mut setup.fstop,
            StatedUnit::of("Hz"),
            policy,
            locale,
            fixed_grid,
        );
    }
    let previous_output = setup.output.clone();
    design_name_row(
        ui,
        NOISE_FIELD_LABELS[4],
        DesignNameKind::Net,
        true,
        &mut setup.output,
        names,
    );
    if setup.output != previous_output {
        // Once the output field is edited it owns both nodes; a hidden
        // legacy reference must not leak into it.
        setup.reference = "0".to_owned();
    }
    design_name_row(
        ui,
        NOISE_FIELD_LABELS[5],
        DesignNameKind::Source,
        false,
        &mut setup.input,
        names,
    );
    if let Some(selection) = noise_enum_choice_row(
        ui,
        NOISE_FIELD_LABELS[6],
        &NOISE_CONTRIBUTION_CHOICES,
        setup.contribution_detail.selection_index(),
    ) && let Some(detail) = NoiseContributionDetail::from_selection_index(selection)
    {
        setup.contribution_detail = detail;
    }
    // A density at one frequency has no band to integrate over, so a sweep
    // over a variable offers no integration to choose.
    if over_frequency
        && let Some(selection) = noise_enum_choice_row(
            ui,
            NOISE_FIELD_LABELS[7],
            &NOISE_INTEGRATION_CHOICES,
            setup.integration_mode.selection_index(),
        )
        && let Some(mode) = NoiseIntegrationMode::from_selection_index(selection)
    {
        setup.integration_mode = mode;
    }
}
