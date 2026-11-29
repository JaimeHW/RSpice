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
    choice_row, choice_row_with_disabled, hinted_input_row_enabled, hinted_name_input_row_enabled,
    input_row, input_row_enabled, name_input_row,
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
    let checkpoint = &mut setup.checkpoint;
    let held = if checkpoint.retain_trials {
        checkpoint.publish_every.clone()
    } else {
        String::new()
    };
    let mut every = held.clone();
    hinted_input_row_enabled(ui, "Save state every", &mut every, "never", true)
        .on_hover_text("Trials between the states the run saves for a later run to continue from; the last trials are saved as the run ends. Empty saves none.");
    if every != held {
        checkpoint.retain_trials = !every.trim().is_empty();
        if checkpoint.retain_trials {
            checkpoint.publish_every = every;
        }
    }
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

/// What Continue from says when the trials it continued from have gone.
const STATE_GONE: &str =
    "The trials this continued from are no longer kept. Choose another run, or Nothing.";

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

/// What a Monte Carlo can continue from: a run that saved this analysis'
/// trials, every point's together, or an imported state file.
struct Source {
    /// The run's name, or the file's, and how many trials it holds.
    label: String,
    states: Vec<crate::state::MonteCarloCheckpointEvidence>,
    imported: bool,
}

/// Every run that saved this analysis' trials, newest first, then every
/// imported state file. Nothing is decoded: the label reads the trial count
/// the state carries.
fn sources(
    simulation: &crate::state::SimulationState,
    selected: crate::product::AnalysisInstanceId,
) -> Vec<Source> {
    let mut sources = simulation
        .retained
        .runs
        .iter()
        .filter_map(|run| {
            let states = run
                .analyses
                .iter()
                .filter(|analysis| {
                    analysis.provenance().is_some_and(|provenance| {
                        provenance.authored_source_instance_id() == selected
                    })
                })
                .filter_map(|analysis| analysis.monte_carlo_checkpoint.clone())
                .collect::<Vec<_>>();
            let trials = states
                .iter()
                .map(crate::state::MonteCarloCheckpointEvidence::completed_trials)
                .max()?;
            Some(Source {
                label: format!("{} \u{b7} {trials} trials", run.name()),
                states,
                imported: false,
            })
        })
        .collect::<Vec<_>>();
    sources.extend(
        simulation
            .retained
            .imported_monte_carlo_checkpoints
            .iter()
            .map(|entry| Source {
                label: format!(
                    "{} \u{b7} {} trials",
                    entry.name(),
                    entry.checkpoint().completed_trials()
                ),
                states: vec![entry.checkpoint().clone()],
                imported: true,
            }),
    );
    sources
}

/// The trial after the last one any of `states` holds: where a run that
/// continues from them starts drawing, so it draws no trial twice.
fn next_trial(states: &[crate::state::MonteCarloCheckpointEvidence]) -> Option<usize> {
    states
        .iter()
        .filter_map(|state| {
            rspice_results::monte_carlo_checkpoint::StudyMonteCarloCheckpoint::from_bytes_with_limits(
                state.bytes(),
                rspice_core::ResourceLimits::default(),
                &rspice_core::NoAbort,
            )
            .ok()?
            .completed_indices()
            .max()
        })
        .max()
        .map(|last| last + 1)
}

/// The Continue from row: the run, or the imported state file, whose trials
/// this Monte Carlo continues. Choosing a run chooses every point's trials,
/// which preparation pairs with the points by their population; the run
/// saves its own trials too, and starts drawing after the last trial held,
/// so no trial is drawn twice. An imported file chosen here can be let go
/// of again.
pub(in crate::workbench::surfaces::simulate) fn checkpoint_sources(
    ui: &mut Ui,
    setup: &mut McDialogState,
    simulation: &crate::state::SimulationState,
    selected: crate::product::AnalysisInstanceId,
) -> Option<crate::workbench::surfaces::simulate::checkpoint_exchange::Action> {
    use crate::workbench::surfaces::simulate::checkpoint_exchange::Action;
    let sources = sources(simulation, selected);
    let resume = &setup.checkpoint.resume;
    let chosen = if resume.is_empty() {
        Some(0)
    } else {
        sources
            .iter()
            .position(|source| {
                source.states.len() == resume.len()
                    && source
                        .states
                        .iter()
                        .all(|state| resume.contains(&state.digest()))
            })
            .map(|index| index + 1)
    };
    let mut options = vec!["Nothing"];
    options.extend(sources.iter().map(|source| source.label.as_str()));
    if chosen.is_none() {
        options.push("Trials no longer kept");
    }
    let mut index = chosen.unwrap_or(options.len() - 1);
    if super::choice_row(ui, "Continue from", &options, &mut index) {
        match index.checked_sub(1).map(|index| sources.get(index)) {
            None => setup.checkpoint.resume.clear(),
            Some(Some(source)) => {
                setup.checkpoint.resume =
                    source.states.iter().map(|state| state.digest()).collect();
                setup.checkpoint.retain_trials = true;
                if let Some(next) = next_trial(&source.states) {
                    setup.first_trial = next.to_string();
                }
            }
            Some(None) => {}
        }
    }
    let mut action = None;
    if let Some(source) = chosen
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| sources.get(index))
        .filter(|source| source.imported)
        && super::action_line(ui, "Remove imported file")
    {
        action = Some(Action::Remove(source.states[0].digest()));
        setup.checkpoint.resume.clear();
    }
    if chosen.is_none() {
        super::field_advisory(ui, STATE_GONE);
    }
    action
}
