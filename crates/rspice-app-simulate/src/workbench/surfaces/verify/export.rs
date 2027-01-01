//! Writing what a Verify page shows to a file the reader picks.
//!
//! Every page exports through [`save`], so they ask in the same dialog, and
//! [`poll`] says how it went in the same words: the name of the file on the
//! status bar, or under the toolbar why there is none.

use super::*;
use crate::io::file_exchange::{self, FileKind};

const fn csv(subject: &'static str, fallback_name: &'static str) -> FileKind {
    FileKind {
        label: "Comma-separated values",
        extensions: &["csv"],
        subject,
        fallback_name,
    }
}

pub(super) const SPECIFICATIONS: FileKind = csv("The specification sheet", "specifications.csv");
pub(super) const CORNERS: FileKind = csv("The corners table", "corners.csv");
pub(super) const YIELD: FileKind = csv("The yield table", "monte-carlo-yield.csv");
pub(super) const TRIALS: FileKind = csv("The trials table", "monte-carlo-trials.csv");
pub(super) const CONTRIBUTORS: FileKind =
    csv("The contributors table", "monte-carlo-contributors.csv");
pub(super) const REFERENCE: FileKind = FileKind {
    label: "ZIP archive",
    extensions: &["zip"],
    subject: "The reference comparison",
    fallback_name: "rspice-reference-ci.zip",
};

fn exchange() -> egui::Id {
    egui::Id::new("workbench.verify.export")
}

/// Ask the reader where to write `bytes`, the whole of a file of `kind`.
pub(super) fn save(
    ctx: &egui::Context,
    session: &mut VerificationSessionState,
    kind: FileKind,
    bytes: Vec<u8>,
) {
    let asked =
        file_exchange::save_file(ctx, exchange(), kind, kind.fallback_name.to_owned(), bytes);
    record_action(session, asked);
}

/// Say how the last export went, once it has.
pub(super) fn poll(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    match file_exchange::take_saved(ctx, exchange()) {
        Some(Ok(Some(file))) => cx.wb.prompt(format!("Saved {}.", file.name)),
        Some(Err(problem)) => record_action(&mut cx.state.verification, Err(problem)),
        Some(Ok(None)) | None => {}
    }
}
