//! The Monte Carlo form: how many trials, drawn from where, and with what
//! spread.
//!
//! Where the spread comes from decides whether two of these rows are read at
//! all. Under deck statistics the deck states its own spread and its own
//! distribution, so both rows go quiet and a note says how far the deck's
//! statistics reach: a reader who expects only `.param` tolerances to move is
//! owed the model cards.

use egui::Ui;

use crate::simulation::dialog::McDialogState;

use super::{
    choice_row, choice_row_with_disabled, field_note, hinted_input_row_enabled,
    hinted_name_input_row_enabled, input_row, input_row_enabled, name_input_row,
};

/// Render the Monte Carlo fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut McDialogState,
    bases: &[(crate::product::AnalysisInstanceId, String)],
) {
    super::study_base_row(
        ui,
        &mut setup.base_analysis,
        bases,
        "Operating point: all node voltages",
    );
    let configured = setup.base_analysis.is_some();
    hinted_name_input_row_enabled(
        ui,
        "Measurements",
        &mut setup.measurements,
        "A .MEAS name, scalar:name, last:signal or bin:index:quantity[:signal]; separate with semicolons",
        configured,
    );
    input_row(ui, "Histogram bins", &mut setup.histogram_bins);
    input_row(ui, "First trial index", &mut setup.first_trial);
    input_row(ui, "Samples", &mut setup.num_runs);
    input_row(ui, "Seed", &mut setup.seed)
        .on_hover_text("An integer from 0 to 18446744073709551615. Leave blank to use the repeatable default seed.");
    choice_row(
        ui,
        "From",
        &["parameters", "deck", "custom"],
        &mut setup.variation_source_idx,
    );
    // The spread and its shape belong to the parameter-tolerance
    // source. Under deck statistics the deck states its own spread, so
    // these two rows would be read by nothing.
    let states_spread = setup.variation_source_idx == 0;
    if setup.variation_source_idx == 2 {
        custom_statistics(ui, setup);
    }
    input_row_enabled(ui, "Spread %", &mut setup.variation_pct, states_spread);
    choice_row_with_disabled(
        ui,
        "Vary",
        &["Gaussian", "Uniform", "Worst case"],
        &mut setup.distribution_idx,
        &if states_spread {
            Vec::new()
        } else {
            (0..3)
                .map(|index| (index, "the deck states its own distribution"))
                .collect::<Vec<_>>()
        },
    );
    // The subset narrows only the stated-spread source. A deck that states its
    // own statistics names what it varies itself, and the engine refuses a
    // generic filter beside them, so the field goes quiet with the two above.
    hinted_name_input_row_enabled(
        ui,
        "Vary only",
        &mut setup.vary_only,
        "empty = every parameter",
        states_spread,
    );
    confidence_fields(ui, setup);
    super::sub_header(ui, "Retained trials");
    super::switch_row(
        ui,
        "Retain trials for resume",
        &mut setup.checkpoint.retain_trials,
    );
    input_row_enabled(ui, "Checkpoint every", &mut setup.checkpoint.publish_every, setup.checkpoint.retain_trials)
        .on_hover_text("Publish a checkpoint after this many newly completed trials. Normal completion also saves the final remainder. A forced browser stop can recover only trials already published.");
}

fn confidence_fields(ui: &mut Ui, setup: &mut McDialogState) {
    input_row(ui, "Confidence %", &mut setup.confidence_pct)
        .on_hover_text("Two-sided confidence interval for each population mean; strictly between 0 and 100%. This is separate from yield confidence and population percentiles.");
    choice_row(
        ui,
        "Mean interval",
        &["Student t", "bootstrap"],
        &mut setup.confidence_method_idx,
    );
    let bootstrap = setup.confidence_method_idx == 1;
    input_row_enabled(ui, "Resamples", &mut setup.bootstrap_resamples, bootstrap)
        .on_hover_text("Number of percentile-bootstrap resamples, at least two. More resamples improve percentile resolution and take longer.");
    input_row_enabled(ui, "Bootstrap seed", &mut setup.bootstrap_seed, bootstrap)
        .on_hover_text("An integer from 0 to 18446744073709551615 for the resampling stream. Changing it leaves the circuit trials unchanged.");
}

/// What the checkpoint list says when it has nothing to offer.
const NO_CHECKPOINTS: &str =
    "No checkpoints available. Run with trial retention enabled or import a checkpoint file.";

/// What it says while the checkpoints it lists cannot be chosen.
const RETENTION_OFF: &str = "Trial retention is off, so no checkpoint can be resumed.";

/// The refusal a chosen checkpoint that has gone away earns.
const CHECKPOINT_GONE: &str = "A selected checkpoint is no longer available. Restore its run, import its checkpoint file, or clear the selection.";
fn custom_statistics(ui: &mut Ui, setup: &mut McDialogState) {
    super::sub_header(ui, "Parameter distributions");
    let mut remove = None;
    for (index, row) in setup.variations.iter_mut().enumerate() {
        ui.push_id(("mc-variation", index), |ui| {
            name_input_row(ui, "Parameter", &mut row.parameter);
            choice_row(ui, "Scope", &["Process", "Mismatch"], &mut row.scope);
            choice_row(
                ui,
                "Distribution",
                &["Gaussian", "Uniform", "Lognormal"],
                &mut row.distribution,
            );
            input_row(ui, "Spread", &mut row.spread);
            super::switch_row(ui, "Scale spread by nominal (%)", &mut row.percent);
            hinted_input_row_enabled(ui, "Lower bound", &mut row.lower, "unbounded", true);
            hinted_input_row_enabled(ui, "Upper bound", &mut row.upper, "unbounded", true);
            hinted_input_row_enabled(
                ui,
                "Truncate at sigma",
                &mut row.sigma_cutoff,
                "unbounded",
                row.distribution != 1,
            );
            let bounded = !row.lower.trim().is_empty()
                || !row.upper.trim().is_empty()
                || (row.distribution != 1 && !row.sigma_cutoff.trim().is_empty());
            input_row_enabled(
                ui,
                "Maximum sampling attempts",
                &mut row.max_attempts,
                bounded,
            );
            if super::action_line(ui, "Remove variation") {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        setup.variations.remove(index);
    }
    if super::action_line(ui, "+ Add parameter variation") {
        setup.variations.push(Default::default());
    }
    super::sub_header(ui, "Parameter correlations");
    let mut remove = None;
    for (index, row) in setup.correlations.iter_mut().enumerate() {
        ui.push_id(("mc-correlation", index), |ui| {
            choice_row(ui, "Scope", &["Process", "Mismatch"], &mut row.scope);
            name_input_row(ui, "Parameters", &mut row.parameters);
            input_row(ui, "Correlation", &mut row.coefficient);
            if super::action_line(ui, "Remove correlation") {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        setup.correlations.remove(index);
    }
    if super::action_line(ui, "+ Add correlation") {
        setup.correlations.push(Default::default());
    }
}

/// Offer retained evidence without decoding or cloning large trial buffers on
/// every frame. The controller resolves and validates selected bytes at prepare.
pub(in crate::workbench::surfaces::simulate) fn checkpoint_sources(
    ui: &mut Ui,
    setup: &mut McDialogState,
    simulation: &crate::state::SimulationState,
    selected: crate::product::AnalysisInstanceId,
) -> Option<crate::workbench::surfaces::simulate::checkpoint_exchange::Action> {
    use crate::workbench::surfaces::simulate::checkpoint_exchange;
    let mut action = None;
    super::sub_header(ui, "Resume previous trials");
    if super::action_line(ui, "Import checkpoint…") {
        action = Some(checkpoint_exchange::Action::Import);
    }
    let mut seen = std::collections::HashSet::new();
    let candidates = simulation
        .retained
        .runs
        .iter()
        .rev()
        .flat_map(|run| {
            run.analyses.iter().filter_map(move |analysis| {
                if analysis.provenance()?.authored_source_instance_id() != selected {
                    return None;
                }
                let checkpoint = analysis.monte_carlo_checkpoint.as_ref()?;
                Some((
                    format!(
                        "{} · {} · {} trials",
                        run.label,
                        analysis.label,
                        checkpoint.completed_trials()
                    ),
                    checkpoint.clone(),
                ))
            })
        })
        .chain(
            simulation
                .retained
                .imported_monte_carlo_checkpoints
                .iter()
                .map(|entry| {
                    (
                        format!(
                            "Imported · {} · {} trials",
                            entry.name(),
                            entry.checkpoint().completed_trials()
                        ),
                        entry.checkpoint().clone(),
                    )
                }),
        )
        .filter(|(_, checkpoint)| seen.insert(checkpoint.digest()))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        field_note(ui, NO_CHECKPOINTS);
    } else if !setup.checkpoint.retain_trials {
        field_note(ui, RETENTION_OFF);
    }
    for (label, checkpoint) in candidates {
        let digest = checkpoint.digest();
        let mut chosen = setup.checkpoint.resume.contains(&digest);
        ui.push_id(digest, |ui| {
            ui.add_enabled_ui(setup.checkpoint.retain_trials, |ui| {
                if super::switch_row(ui, &label, &mut chosen) {
                    if chosen {
                        setup.checkpoint.resume.push(digest);
                    } else {
                        setup.checkpoint.resume.retain(|id| *id != digest);
                    }
                }
            });
            if super::action_line(ui, "Inspect checkpoint") {
                action = Some(checkpoint_exchange::Action::Inspect(
                    label,
                    checkpoint.clone(),
                ));
            }
            if super::action_line(ui, "Export checkpoint…") {
                action = Some(checkpoint_exchange::Action::Export(checkpoint.clone()));
            }
            if simulation
                .retained
                .imported_monte_carlo_checkpoints
                .get(digest)
                .is_some()
                && super::action_line(ui, "Remove imported copy")
            {
                action = Some(checkpoint_exchange::Action::Remove(digest));
                setup.checkpoint.resume.retain(|id| *id != digest);
            }
        });
    }
    if setup
        .checkpoint
        .resume
        .iter()
        .any(|digest| !seen.contains(digest))
    {
        super::field_advisory(ui, CHECKPOINT_GONE);
    }
    if !setup.checkpoint.resume.is_empty()
        && super::action_line(ui, "Clear selection — simulate all requested trials")
    {
        setup.checkpoint.resume.clear();
    }
    action
}
