//! The states a run saved, to files from the run's row in Results, and a
//! transient's state file back in; the files themselves are written through
//! the transient's own module.
use rspice_results::transient_checkpoint::TransientCheckpointEvidence;

use super::transient_checkpoint_exchange::KIND;
use crate::io::file_exchange;
use crate::product::ProjectId;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::StateFileAction;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight};
use rspice_app_workbench::workbench::docks::console::runs::saved_states;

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
            let state = held.analyses.get(result)?.transient_checkpoint.clone()?;
            Some((stem, state))
        });
    match held {
        Some((stem, state)) => {
            super::transient_checkpoint_exchange::begin_export(ctx, model, &state, stem);
        }
        None => model.report_failure(
            "State export failed",
            "That run no longer holds the state. Choose a run in Results that does.",
        ),
    }
}

/// Open a transient's state file to import.
pub fn begin_state_import(ctx: &egui::Context, model: &mut Model) {
    let limit = rspice_core::ResourceLimits::default().max_external_data_bytes;
    match file_exchange::open_binary_file(ctx, state_import_id(), KIND, limit) {
        Ok(()) => ctx.data_mut(|data| {
            data.insert_temp(state_owner_id(), Owner::of(model));
        }),
        Err(error) => model.report_failure("State import failed", error),
    }
}

/// Keep the state file `name` among the imported transient states; whether
/// it was not kept already.
fn import_state(model: &mut Model, name: String, bytes: Vec<u8>) -> Result<bool, String> {
    let state =
        TransientCheckpointEvidence::from_bytes(bytes.into()).map_err(|error| error.to_string())?;
    model
        .simulation
        .retained
        .imported_transient_checkpoints
        .insert(name, state)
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
}
