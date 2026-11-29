//! The states a run saved, to files from the run's row in Results, and state
//! files of either kind back in: a Monte Carlo's trials as a portable
//! journal, a transient's state through its own module.
use rspice_formats::monte_carlo_checkpoint as checkpoint_file;
use rspice_results::transient_checkpoint::TransientCheckpointEvidence;

use crate::io::file_exchange::{self, FileKind};
use crate::product::ProjectId;
use crate::state::MonteCarloCheckpointEvidence;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::StateFileAction;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight};
use rspice_app_workbench::workbench::docks::console::runs::saved_states;

pub(super) enum Action {
    Transient(super::transient_checkpoint_exchange::Action),
    /// Let go of the imported state file with this content.
    Remove(crate::product::ContentDigest),
}
pub(super) fn apply(cx: &mut Cx<'_, SimulateFeature>, action: Action) {
    match action {
        Action::Transient(action) => super::transient_checkpoint_exchange::apply(cx, action),
        Action::Remove(digest) => {
            if cx
                .model
                .simulation
                .retained
                .imported_monte_carlo_checkpoints
                .remove(digest)
            {
                invalidate_preflight(cx);
            }
        }
    }
}

const KIND: FileKind = FileKind {
    label: "RSpice Monte Carlo state",
    extensions: &["rspice-mc", "json"],
    subject: "The Monte Carlo state",
    fallback_name: "Monte Carlo state",
};
fn export_id() -> egui::Id {
    egui::Id::new("simulation.mc.export")
}

/// Either kind of state file, as Import state… offers them.
const STATE_KIND: FileKind = FileKind {
    label: "RSpice state",
    extensions: &["rspice-tran", "rspice-mc"],
    subject: "The state file",
    fallback_name: "State",
};
pub fn state_import_id() -> egui::Id {
    egui::Id::new("simulation.state.import")
}
fn state_owner_id() -> egui::Id {
    egui::Id::new("simulation.state.import-owner")
}

/// The design an import was started for: a picker that answers after the
/// design changed imports nothing into its replacement.
#[derive(Clone, PartialEq, Eq)]
struct Owner {
    project: ProjectId,
    epoch: u64,
}
impl Owner {
    fn of(model: &Model) -> Self {
        Self {
            project: model.workspace.content.project.id(),
            epoch: model.design_execution_epoch,
        }
    }
}

/// Answer a run's row in Results: save the state it names under
/// `<test>-<analysis>-<time>`, or open a state file to import.
pub fn answer_state_file(ctx: &egui::Context, model: &mut Model, action: StateFileAction) {
    let StateFileAction::Export { run, result } = action else {
        begin_state_import(ctx, model);
        return;
    };
    let held = model
        .simulation
        .retained
        .runs
        .iter()
        .find(|held| held.run_id == run)
        .and_then(|held| {
            let stem = saved_states(model, held)
                .into_iter()
                .find(|saved| saved.result == result)?
                .stem;
            let analysis = held.analyses.get(result)?;
            Some((
                stem,
                analysis.transient_checkpoint.clone(),
                analysis.monte_carlo_checkpoint.clone(),
            ))
        });
    match held {
        Some((stem, Some(state), _)) => {
            super::transient_checkpoint_exchange::begin_export(ctx, model, &state, stem);
        }
        Some((stem, None, Some(state))) => begin_export(ctx, model, &state, stem),
        _ => model.report_failure(
            "State export failed",
            "That run no longer holds the state. Choose a run in Results that does.",
        ),
    }
}

/// Open a transient's or a Monte Carlo's state file to import.
pub fn begin_state_import(ctx: &egui::Context, model: &mut Model) {
    let limit = checkpoint_file::size_limit()
        .max(rspice_core::ResourceLimits::default().max_external_data_bytes);
    match file_exchange::open_binary_file(ctx, state_import_id(), STATE_KIND, limit) {
        Ok(()) => ctx.data_mut(|data| {
            data.insert_temp(state_owner_id(), Owner::of(model));
        }),
        Err(error) => model.report_failure("State import failed", error),
    }
}

/// Keep the state file `name` among the imported states of its kind, which
/// its extension names; whether it was not kept already.
fn import_state(model: &mut Model, name: String, bytes: Vec<u8>) -> Result<bool, String> {
    let retained = &mut model.simulation.retained;
    if name.to_ascii_lowercase().ends_with(".rspice-tran") {
        let state = TransientCheckpointEvidence::from_bytes(bytes.into())
            .map_err(|error| error.to_string())?;
        return retained.imported_transient_checkpoints.insert(name, state);
    }
    if bytes.len() > checkpoint_file::size_limit() {
        return Err(format!(
            "{name} is larger than a Monte Carlo state file can be."
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("{name} is not a transient's or a Monte Carlo's state file."))?;
    let state = checkpoint_file::decode(&text).map_err(|error| error.to_string())?;
    retained
        .imported_monte_carlo_checkpoints
        .insert(name, state)
}

/// Save `checkpoint` to a file the picker offers as `stem`.
pub fn begin_export(
    ctx: &egui::Context,
    model: &mut Model,
    checkpoint: &MonteCarloCheckpointEvidence,
    stem: String,
) {
    let result = checkpoint_file::encode(checkpoint)
        .map_err(|error| error.to_string())
        .and_then(|bytes| {
            file_exchange::save_file(ctx, export_id(), KIND, format!("{stem}.rspice-mc"), bytes)
        });
    if let Err(error) = result {
        model.report_failure("State export failed", error);
    }
}

/// Hosted every frame, even when the user closes the analysis editor or changes
/// workspace. Taking stale picker results releases their bounded mailbox.
pub fn poll(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    if let Some(outcome) = file_exchange::take_opened_binary(ctx, state_import_id()) {
        let owner = ctx.data_mut(|data| {
            let owner = data.get_temp::<Owner>(state_owner_id());
            data.remove::<Owner>(state_owner_id());
            owner
        });
        if owner.as_ref() == Some(&Owner::of(cx.model)) {
            let imported = outcome.and_then(|file| {
                file.map(|file| {
                    let name = file.name.clone();
                    import_state(cx.model, file.name, file.bytes).map(|new| (name, new))
                })
                .transpose()
            });
            match imported {
                Ok(Some((name, true))) => {
                    invalidate_preflight(cx);
                    cx.wb.prompt(format!(
                        "Imported {name}; choose it under Continue from on its analysis."
                    ));
                }
                Ok(Some((name, false))) => cx.wb.prompt(format!("{name} is already imported.")),
                Ok(None) => {}
                Err(error) => cx.model.report_failure("State import failed", error),
            }
        }
    }
    if let Some(outcome) = file_exchange::take_saved(ctx, export_id()) {
        match outcome {
            Ok(Some(file)) => cx.wb.prompt(format!("Saved {}.", file.name)),
            Ok(None) => {}
            Err(error) => cx.model.report_failure("State export failed", error),
        }
    }
}
