//! The answer to a save that met its file changed since this window opened
//! it: what differs, document by document and on which side, and what each
//! choice keeps.

use egui::Context;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{CELL_PAD, Cell, Column, DataTable, fitted_standard_width};
use crate::ui::widgets::{DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize};
use crate::workbench::lifecycle::project_lifecycle::{ConflictDifference, SaveConflict};

/// What the reader chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveConflictAnswer {
    /// Keep this window's project as a new project, with a history of its
    /// own, or its schematic in another file; the saved file stays as it is.
    SaveCopy,
    /// Replace the saved file with this window's work.
    SaveOver,
    /// Open the saved file in place of this window's project.
    OpenSaved,
    /// Write nothing; the changes here stay unsaved.
    Keep,
}

/// What each answer but a copy replaces, and where that stays.
pub const SAVE_CONFLICT_HINT: &str = "Saving over it replaces the saved version. \
     Opening the saved project replaces the work in this window. \
     The version replaced stays on the Recovery page as a checkpoint.";

/// The least width of a document's name in the table.
const DOCUMENT_MIN_W: f32 = 200.0;

/// Ask what to do with a save that met its file changed. Returns the answer
/// once the reader gives one.
pub fn save_conflict_dialog(conflict: &SaveConflict, ctx: &Context) -> Option<SaveConflictAnswer> {
    let sentence = conflict.sentence();
    let choice = Dialog::new("The saved project changed", "Save a copy\u{2026}")
        .description(&sentence)
        .size(DialogSize::Confirmation)
        .flush_body()
        .secondary("Save over it")
        .ghost("Open the saved project")
        .hint(SAVE_CONFLICT_HINT)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(
                    DIALOG_BODY_INSET as i8,
                    tokens::SP_4 as i8,
                ))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(&sentence)
                            .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                            .color(Tokens::get(ui.ctx()).color.text),
                    );
                });
            if !conflict.differences.is_empty() {
                differences_table(ui, &conflict.differences);
            }
        });
    match choice {
        DialogChoice::None => None,
        DialogChoice::Primary => Some(SaveConflictAnswer::SaveCopy),
        DialogChoice::Secondary => Some(SaveConflictAnswer::SaveOver),
        DialogChoice::Ghost => Some(SaveConflictAnswer::OpenSaved),
        DialogChoice::Cancelled => Some(SaveConflictAnswer::Keep),
    }
}

/// Ask what to do with the save of a schematic opened on its own, `name`,
/// whose file changed: keep both versions, replace the one on disk, or write
/// nothing. `backup` says that the version replaced is kept beside it.
/// Returns the answer once the reader gives one.
pub fn schematic_conflict_dialog(
    name: &str,
    backup: bool,
    ctx: &Context,
) -> Option<SaveConflictAnswer> {
    let sentence = format!("\u{201c}{name}\u{201d} changed on disk after it was opened here.");
    let hint = if backup {
        format!("Saving over it keeps the version on disk as {name}.bak.")
    } else {
        "Saving over it replaces the version on disk.".to_owned()
    };
    let choice = Dialog::new("The schematic's file changed", "Save as\u{2026}")
        .description(&sentence)
        .size(DialogSize::Confirmation)
        .secondary("Save over it")
        .hint(&hint)
        .show(ctx, |ui| {
            ui.label(
                egui::RichText::new(&sentence)
                    .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                    .color(Tokens::get(ui.ctx()).color.text),
            );
        });
    match choice {
        DialogChoice::None => None,
        DialogChoice::Primary => Some(SaveConflictAnswer::SaveCopy),
        DialogChoice::Secondary => Some(SaveConflictAnswer::SaveOver),
        DialogChoice::Ghost | DialogChoice::Cancelled => Some(SaveConflictAnswer::Keep),
    }
}

/// Each document that differs and where it changed, edge to edge.
fn differences_table(ui: &mut egui::Ui, differences: &[ConflictDifference]) {
    const CHANGED_IN: &str = "Changed in";
    let sides: Vec<Cell> = differences
        .iter()
        .map(|difference| Cell::text(difference.side.label()))
        .collect();
    let edge = DIALOG_BODY_INSET - CELL_PAD;
    let columns = [
        Column::reading("Document", DOCUMENT_MIN_W + edge),
        Column::words(
            CHANGED_IN,
            fitted_standard_width(ui, CHANGED_IN, sides.iter()) + edge,
        ),
    ];
    DataTable::new("project.save_conflict", &columns, differences.len())
        .standard_rows()
        .edge_inset(DIALOG_BODY_INSET)
        .show(ui, |row| {
            let Some(difference) = differences.get(row) else {
                return Vec::new();
            };
            vec![
                Cell::text(difference.document.label()),
                Cell::text(difference.side.label()).secondary(),
            ]
        });
}
