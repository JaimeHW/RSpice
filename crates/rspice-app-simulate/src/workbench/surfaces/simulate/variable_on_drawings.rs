//! The parts on the drawings that read a variable by the name it had.
//!
//! A variable's new name reaches every place of its tests at once. The parts
//! that read it stand on drawings, which other tests may simulate too, so the
//! rename stops there and asks: this dialog lists them, says which other
//! tests have a variable of the old name, and renames the parts as one step
//! that Undo takes back in Simulate and in Design.

use rspice_ui_kit::accessibility::counted;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Dialog, DialogSize};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight};
use crate::workbench::state::{SimulationWorkflowDialog, VariableOnDrawingsDraft};

use super::workflows::finish_workflow_choice;

/// Ask about the parts on the drawings that still read `from`, once the
/// variable is called `to`. Where only notes, stimuli or drawings that are
/// not to be edited read it, there is nothing to ask and the status bar names
/// them.
pub(super) fn offer(cx: &mut Cx<'_, SimulateFeature>, from: &str, to: &str) {
    let readers = cx.model.variable_on_drawings(from, to);
    if readers.places.is_empty() {
        if !readers.kept.is_empty() {
            cx.wb.prompt_warning(still_read(&readers.kept, from));
        }
        return;
    }
    cx.state.simulation_workflow = Some(SimulationWorkflowDialog::VariableOnDrawings(
        VariableOnDrawingsDraft {
            from: from.to_owned(),
            to: to.to_owned(),
            places: readers.places,
            kept: readers.kept,
            other_tests: cx.model.other_tests_with_variable(from),
            error: None,
        },
    ));
}

/// What keeps reading the name `from`, as a sentence that says what to do.
fn still_read(kept: &[String], from: &str) -> String {
    format!(
        "{} on the drawings still {} {from}. Change it there.",
        kept.join(", "),
        if kept.len() == 1 { "reads" } else { "read" }
    )
}

pub(super) fn variable_on_drawings_dialog(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    draft: VariableOnDrawingsDraft,
) {
    let VariableOnDrawingsDraft { from, to, .. } = &draft;
    let choice = Dialog::new(format!("Rename {from} on the drawings"), "Rename")
        .description("Gives the parts that read the variable its new name.")
        .size(DialogSize::Transaction)
        .ghost("Leave the parts")
        .hint("This can be undone with Undo.")
        .show(ctx, |ui| {
            let t = Tokens::get(ui.ctx());
            let line = |ui: &mut egui::Ui, text: String, weight, color| {
                ui.label(
                    egui::RichText::new(text)
                        .font(theme::sans(tokens::FS_0, weight))
                        .color(color),
                );
                ui.add_space(6.0);
            };
            line(
                ui,
                format!(
                    "The variable is called {to} now. {} on the drawings still {} {from}:",
                    counted(draft.places.len(), "place", "places"),
                    if draft.places.len() == 1 {
                        "reads"
                    } else {
                        "read"
                    }
                ),
                FontWeight::Regular,
                t.color.text,
            );
            ui.label(
                egui::RichText::new(draft.places.join(", "))
                    .font(theme::field_mono())
                    .color(t.color.text),
            );
            ui.add_space(8.0);
            if !draft.other_tests.is_empty() {
                line(
                    ui,
                    format!(
                        "{} also {} a variable {from}. Its value no longer reaches these parts \
                         once they are renamed.",
                        draft.other_tests.join(", "),
                        if draft.other_tests.len() == 1 {
                            "has"
                        } else {
                            "have"
                        }
                    ),
                    FontWeight::Medium,
                    t.color.warn,
                );
            }
            if !draft.kept.is_empty() {
                line(
                    ui,
                    still_read(&draft.kept, from),
                    FontWeight::Regular,
                    t.color.text_dim,
                );
            }
            if let Some(error) = &draft.error {
                line(ui, error.clone(), FontWeight::Medium, t.color.err);
            }
        });
    finish_workflow_choice(cx, choice, draft, rename_parts);
}

/// Rename the parts, as the dialog's button does. Says what changed.
pub(super) fn rename_parts(
    cx: &mut Cx<'_, SimulateFeature>,
    draft: &VariableOnDrawingsDraft,
) -> Result<String, String> {
    let VariableOnDrawingsDraft { from, to, .. } = draft;
    let parts = cx.model.rename_variable_on_drawings(from, to)?;
    cx.model.invalidate_source_evidence();
    let _kept_as_it_was = cx.model.sync_active_schematic_to_workspace();
    invalidate_preflight(cx);
    Ok(format!(
        "Renamed {from} to {to} in {}.",
        counted(parts, "part", "parts")
    ))
}
