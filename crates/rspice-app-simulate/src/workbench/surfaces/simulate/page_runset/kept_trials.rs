//! Import… on the Sampling form's Kept trials row: trials another project's
//! Monte Carlo run kept for this campaign, read into the run history, so the
//! next run adopts them rather than solving them again.

use crate::io::file_exchange::{self, FileKind};
use crate::product::ProjectId;
use crate::simulation::kept_trials;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

#[cfg(test)]
mod tests;

/// What the picker offers, and how a refused import names the file.
const KEPT_TRIALS: FileKind = FileKind {
    label: "Kept Monte Carlo trials",
    extensions: &[kept_trials::EXTENSION],
    subject: "The kept trials",
    fallback_name: "kept trials.rspice-trials",
};

/// The frame-context slot the picker posts to.
fn import_id() -> egui::Id {
    egui::Id::new("simulation.run_set.kept_trials.import")
}

/// The slot that says which project asked, so a file that arrives after
/// the project changed is not read into another.
fn owner_id() -> egui::Id {
    egui::Id::new("simulation.run_set.kept_trials.owner")
}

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

/// The largest file the import reads: what this machine's memory holds, or
/// what a browser page can hold where the machine cannot say. The file
/// carries every sample of the trials.
fn file_bytes() -> usize {
    let bytes = rspice_simulation::execution::run_memory::machine_memory()
        .map_or(file_exchange::BROWSER_PAGE_BYTES, |memory| {
            memory.installed_bytes
        });
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// Start an import by asking for the file; it arrives at [`poll`].
pub(super) fn import_from_file(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    match file_exchange::open_file(ctx, import_id(), KEPT_TRIALS, file_bytes()) {
        Ok(()) => {
            let owner = Owner::of(cx.model);
            ctx.data_mut(|data| data.insert_temp(owner_id(), owner));
        }
        Err(error) => cx.model.report_failure(NOT_IMPORTED, error),
    }
}

/// The title of the notice an import that lands nothing raises.
const NOT_IMPORTED: &str = "Trials not imported";

/// Read a file the picker has finished reading into the run history, where
/// the project that asked for it is still the one open.
pub(super) fn poll(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(outcome) = file_exchange::take_opened(ctx, import_id()) else {
        return;
    };
    let owner = ctx.data_mut(|data| {
        let owner = data.get_temp::<Owner>(owner_id());
        data.remove::<Owner>(owner_id());
        owner
    });
    if owner != Some(Owner::of(cx.model)) {
        return;
    }
    match outcome {
        Ok(Some(file)) => match kept_trials::import(cx.model, &file.name, &file.text) {
            Ok(said) => {
                cx.wb.prompt(said);
            }
            Err(error) => cx.model.report_failure(NOT_IMPORTED, error),
        },
        Err(error) => cx.model.report_failure(NOT_IMPORTED, error),
        // A cancelled pick is a choice, and there is nothing to report.
        Ok(None) => {}
    }
}
