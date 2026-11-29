//! A transient's saved state to a file, its packed bytes unchanged, and an
//! imported state file let go of again. State files come in through
//! [`super::checkpoint_exchange::begin_state_import`], which reads either
//! kind.
use crate::io::file_exchange::{self, FileKind};
use crate::product::ContentDigest;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight};
use rspice_results::transient_checkpoint::TransientCheckpointEvidence;

pub enum Action {
    /// Let go of the imported state file with this content.
    Remove(ContentDigest),
}

pub const KIND: FileKind = FileKind {
    label: "RSpice transient state",
    extensions: &["rspice-tran"],
    subject: "The transient state",
    fallback_name: "Transient state",
};
fn export_id() -> egui::Id {
    egui::Id::new("simulation.tran.export")
}

pub fn apply(cx: &mut Cx<'_, SimulateFeature>, action: Action) {
    let Action::Remove(digest) = action;
    if cx
        .model
        .simulation
        .retained
        .imported_transient_checkpoints
        .remove(digest)
    {
        invalidate_preflight(cx);
    }
}

/// Save `checkpoint` to a file the picker offers as `stem`.
pub fn begin_export(
    ctx: &egui::Context,
    model: &mut Model,
    checkpoint: &TransientCheckpointEvidence,
    stem: String,
) {
    if let Err(error) = file_exchange::save_file(
        ctx,
        export_id(),
        KIND,
        format!("{stem}.rspice-tran"),
        checkpoint.bytes().to_vec(),
    ) {
        model.report_failure("State export failed", error);
    }
}

/// Take what the picker of a save brought, even when the editor is closed.
pub fn poll(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    if let Some(outcome) = file_exchange::take_saved(ctx, export_id()) {
        match outcome {
            Ok(Some(file)) => cx.wb.prompt(if cfg!(target_arch = "wasm32") {
                format!("Finish saving {} in your browser.", file.name)
            } else {
                format!("Saved {}.", file.name)
            }),
            Ok(None) => {}
            Err(error) => cx.model.report_failure("State export failed", error),
        }
    }
}
