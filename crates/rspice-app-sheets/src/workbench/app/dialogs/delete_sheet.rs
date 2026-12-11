//! The confirmation a sheet delete asks for when the sheet holds objects.
//!
//! Each delete asks what becomes of them: they go with the sheet, as OrCAD
//! and Virtuoso delete a page with its contents, or they move to a sheet the
//! engineer picks. Either way the delete is one undo step.

use egui::{Context, Id};

use crate::state::SheetId;
use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app::sheets::{self as sheet_actions, SheetDeletePlan};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

const PRIMARY: &str = "Delete sheet";
const DELETE_WITH_SHEET: &str = "Delete with the sheet";

/// A delete that is waiting for its confirmation, as it was planned, and the
/// choice the confirmation holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSheetDelete {
    pub sheet: SheetId,
    pub name: String,
    pub objects: usize,
    /// The sheet its objects move to; `None` deletes them with it.
    pub destination: Option<SheetId>,
}

impl PendingSheetDelete {
    fn title(&self) -> String {
        format!("Delete sheet \u{201c}{}\u{201d}", self.name)
    }

    fn still_planned(&self, plan: &SheetDeletePlan) -> bool {
        matches!(plan, SheetDeletePlan::HasObjects { objects } if *objects == self.objects)
    }
}

/// Draw the confirmation while `pending_delete` waits for one, and run the
/// delete it confirms on `model`.
pub(in crate::workbench) fn render_delete_sheet_confirmation(
    ctx: &Context,
    pending_delete: &mut Option<PendingSheetDelete>,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
) {
    let Some(pending) = pending_delete.as_mut() else {
        return;
    };
    let others = model
        .active_sheet_catalog()
        .map(|catalog| {
            catalog
                .sheets()
                .iter()
                .filter(|sheet| sheet.id() != pending.sheet)
                .map(|sheet| (sheet.id(), sheet.name().to_owned()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if pending
        .destination
        .is_some_and(|destination| others.iter().all(|(id, _)| *id != destination))
    {
        pending.destination = None;
    }
    let options = std::iter::once(DELETE_WITH_SHEET.to_owned())
        .chain(
            others
                .iter()
                .map(|(_, name)| format!("Move to \u{201c}{name}\u{201d}")),
        )
        .collect::<Vec<_>>();
    let selected = pending
        .destination
        .and_then(|destination| others.iter().position(|(id, _)| *id == destination))
        .map_or(0, |index| index + 1);
    let title = pending.title();
    let objects = pending.objects.to_string();
    let description = format!(
        "Sheet \u{201c}{}\u{201d} holds {}. They can go with it or move to another sheet.",
        pending.name,
        sheet_actions::counted_objects(pending.objects)
    );
    let consequence = pending.destination.is_none().then(|| {
        format!(
            "The {} on it are deleted with the sheet.",
            sheet_actions::counted_objects(pending.objects)
        )
    });
    let mut picked = None;
    let choice = CommandForm::new(&title, PRIMARY)
        .describe(&description)
        .destructive()
        .consequence(consequence.as_deref())
        .show(ctx, |rows| {
            rows.value("Objects on it", &objects);
            picked = rows.select(
                "Its objects",
                "sheets.delete_sheet.objects",
                &options[selected],
                &options,
            );
            None::<Id>
        });
    if let Some(index) = picked {
        pending.destination = index
            .checked_sub(1)
            .and_then(|index| others.get(index))
            .map(|(id, _)| *id);
    }
    match choice {
        DialogChoice::Primary => {
            if let Some(pending) = pending_delete.take() {
                confirm_sheet_delete(model, workbench, &pending);
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => *pending_delete = None,
        DialogChoice::Secondary | DialogChoice::None => {}
    }
}

/// Run the confirmed delete, provided it still does what was confirmed.
///
/// Anything that changes the sheet's objects while the confirmation is open
/// changes the outcome, and a delete is not run on an outcome nobody saw.
pub fn confirm_sheet_delete(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    pending: &PendingSheetDelete,
) {
    let plan = sheet_actions::plan_delete(model, pending.sheet);
    if pending.still_planned(&plan) {
        let _ = sheet_actions::commit_delete_sheet(
            model,
            workbench,
            pending.sheet,
            pending.destination,
        );
    } else {
        model.report_failure(
            "Sheet not deleted",
            format!(
                "Sheet \u{201c}{}\u{201d} changed while the delete waited for confirmation, so \
                 nothing was deleted.",
                pending.name
            ),
        );
    }
}
