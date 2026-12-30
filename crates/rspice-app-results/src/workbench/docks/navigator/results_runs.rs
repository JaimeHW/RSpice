//! What a run's row in the data browser offers: show it, overlay it, name
//! it, write a note on it, pin it and delete it, as Assembler's History tab
//! offers a history item View Results, Rename, Notes, Lock and Delete. A
//! pinned run is what Assembler calls a locked one: retention never
//! discards it, and it cannot be deleted until it is unpinned. The states a
//! run saved for a later run to continue from go to files from here, and a
//! state file comes back in. A Monte Carlo run that kept its trials for
//! resume also offers them to another project.

use egui::Ui;

use crate::io::file_exchange::{self, FileKind};
use crate::product::DatasetId;
use crate::simulation::kept_trials;
use crate::state::{RunRetention, SimulationRun, SimulationState};
use crate::ui::theme;
use crate::workbench::documents::result_document::ResultsParts;
use crate::workbench::framework::requests::{StateFile, StateFileAction};

/// The reason Delete and Restore give while a run owns the history.
const RUNNING: &str = "A run is in progress; the history can change when it ends.";

/// Why Export state is faint on a run of a transient that saved none.
const NO_STATE: &str =
    "This run saved no state. Set Save state every on its analysis, and run it again.";

/// What the save picker offers for kept trials, and how a failed save names
/// the file.
const KEPT_TRIALS: FileKind = FileKind {
    label: "Kept Monte Carlo trials",
    extensions: &[kept_trials::EXTENSION],
    subject: "The kept trials",
    fallback_name: "kept trials.rspice-trials",
};

/// The frame-context slot the kept trials' save posts to.
fn kept_trials_id() -> egui::Id {
    egui::Id::new("workbench.results.kept-trials.export")
}

/// The title a failed export of kept trials is said under.
const KEPT_TRIALS_NOT_EXPORTED: &str = "Kept trials not exported";

/// Write the trials `dataset`'s run kept for resume to a file the reader
/// chooses, for another project to import.
pub fn export_kept_trials(
    ctx: &egui::Context,
    state: &ResultsParts<'_>,
    dataset: DatasetId,
) -> Result<(), String> {
    let row = run(state, dataset)?;
    let text = kept_trials::export(row)?;
    file_exchange::save_file(
        ctx,
        kept_trials_id(),
        KEPT_TRIALS,
        format!("Run {} kept trials.{}", row.id, kept_trials::EXTENSION),
        text.into_bytes(),
    )
}

/// Say where the kept trials were written, or why they were not.
pub fn take_exported_trials(ctx: &egui::Context, state: &mut ResultsParts<'_>) {
    match file_exchange::take_saved(ctx, kept_trials_id()) {
        Some(Ok(Some(saved))) => state
            .workbench
            .prompt(format!("Exported the kept trials to {}.", saved.name)),
        Some(Err(error)) => state.report_failure(KEPT_TRIALS_NOT_EXPORTED, error),
        // A cancelled save is a choice, and there is nothing to report.
        Some(Ok(None)) | None => {}
    }
}

fn run<'a>(state: &'a ResultsParts<'_>, dataset: DatasetId) -> Result<&'a SimulationRun, String> {
    state
        .model
        .simulation
        .retained
        .run_by_dataset_id(dataset)
        .ok_or_else(|| "That run is no longer in the run history.".to_owned())
}

fn run_mut<'a>(
    state: &'a mut ResultsParts<'_>,
    dataset: DatasetId,
) -> Result<&'a mut SimulationRun, String> {
    state
        .model
        .simulation
        .retained
        .runs
        .iter_mut()
        .find(|run| run.dataset_id == dataset)
        .ok_or_else(|| "That run is no longer in the run history.".to_owned())
}

/// Name the run `name`; its label goes on carrying the date and time it
/// started.
pub fn rename_run(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
    name: &str,
) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("A run needs a name.".to_owned());
    }
    run_mut(state, dataset)?.rename(name);
    Ok(())
}

/// Write `note` on the run; an empty note removes the one it had.
pub fn write_run_note(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
    note: &str,
) -> Result<(), String> {
    run_mut(state, dataset)?.note = note.trim().to_owned();
    Ok(())
}

/// Why the run cannot be released from its pin, if it cannot: the plan's
/// regression checks compare against it.
pub(super) fn release_refusal(
    state: &ResultsParts<'_>,
    run: &SimulationRun,
) -> Option<&'static str> {
    let plan = run.prepared_receipt()?.simulation_plan_id()?;
    let baseline = state
        .model
        .workspace
        .content
        .plan_data(plan)?
        .regression_baseline_run?;
    (baseline == run.run_id).then_some(
        "This run is the test's regression baseline; choose another in Verify to release it.",
    )
}

/// Pin the run, so retention never discards it, or release it.
pub fn set_run_pinned(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
    pinned: bool,
) -> Result<(), String> {
    let run = run(state, dataset)?;
    if !pinned && let Some(reason) = release_refusal(state, run) {
        return Err(reason.to_owned());
    }
    let run_id = run.run_id;
    let retention = if pinned {
        RunRetention::GoldenBaseline
    } else {
        RunRetention::Pruneable
    };
    state.model.simulation.set_run_retention(run_id, retention);
    Ok(())
}

/// Why the run cannot be deleted, if it cannot.
pub fn delete_refusal(state: &ResultsParts<'_>, dataset: DatasetId) -> Option<String> {
    if state.model.simulation.execution.has_active_execution() {
        return Some(RUNNING.to_owned());
    }
    match run(state, dataset) {
        Ok(run) if run.retention().is_pinned() => {
            Some("The run is pinned; unpin it to delete it.".to_owned())
        }
        Ok(_) => None,
        Err(error) => Some(error),
    }
}

/// Delete the run into the holding area, from which it can be restored
/// until the project closes. Returns what the status bar says.
pub fn delete_run(state: &mut ResultsParts<'_>, dataset: DatasetId) -> Result<String, String> {
    if let Some(reason) = delete_refusal(state, dataset) {
        return Err(reason);
    }
    let label = run(state, dataset)?.label.clone();
    state
        .model
        .simulation
        .delete_runs(|run| run.dataset_id != dataset);
    Ok(format!(
        "Deleted {label}. Restore deleted runs brings it back until the project closes."
    ))
}

/// Why the deleted runs cannot be restored, if they cannot, as a menu row
/// says it.
pub fn restore_refusal(simulation: &SimulationState) -> Option<&'static str> {
    if simulation.retained.deleted_runs.is_empty() {
        Some("no run has been deleted since the project opened")
    } else if simulation.execution.has_active_execution() {
        Some("a run is in progress; the history can change when it ends")
    } else {
        None
    }
}

/// Put every run deleted since the project opened back into the history.
/// Returns what the status bar says.
pub fn restore_deleted_runs(state: &mut ResultsParts<'_>) -> Result<String, String> {
    if let Some(reason) = restore_refusal(&state.model.simulation) {
        return Err(format!("Could not restore deleted runs: {reason}."));
    }
    let restored = state.model.simulation.restore_deleted_runs();
    Ok(format!(
        "Restored {restored} {}.",
        if restored == 1 { "run" } else { "runs" }
    ))
}

/// A menu item that acts when enabled, and says why when not.
fn item(ui: &mut Ui, label: &str, refusal: Option<&str>) -> bool {
    let response = ui.add_enabled(refusal.is_none(), egui::Button::new(label));
    match refusal {
        Some(reason) => {
            response.on_disabled_hover_text(reason);
            false
        }
        None => response.clicked(),
    }
}

/// The room above and under a field on a menu. A menu's rows stand without
/// any, and two fields would touch.
pub(super) const MENU_FIELD_GAP: f32 = 3.0;

/// A one-line field on the menu that commits on Enter, its draft kept while
/// the menu stays open.
fn committed_field(
    ui: &mut Ui,
    id: egui::Id,
    current: &str,
    hint: &str,
    hover: &str,
) -> Option<String> {
    let mut draft = ui
        .ctx()
        .data(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| current.to_owned());
    ui.add_space(MENU_FIELD_GAP);
    let field = refusable_menu_field(ui, id, |ui| {
        ui.add(
            egui::TextEdit::singleline(&mut draft)
                .font(theme::field_sans())
                .hint_text(hint)
                .desired_width(FIELD_WIDTH),
        )
    })
    .on_hover_text(hover);
    ui.add_space(MENU_FIELD_GAP);
    if field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
        ui.ctx().data_mut(|data| data.remove::<String>(id));
        return Some(draft);
    }
    ui.ctx().data_mut(|data| data.insert_temp(id, draft));
    None
}

/// How wide a field on the run menu is.
const FIELD_WIDTH: f32 = 220.0;

/// A menu's field `id`, drawn by `field`: when what was typed in it was
/// refused, framed as a refused value is, with why under it, until it is
/// typed in again.
pub(super) fn refusable_menu_field(
    ui: &mut Ui,
    id: egui::Id,
    field: impl FnOnce(&mut Ui) -> egui::Response,
) -> egui::Response {
    let refused_id = id.with("refused");
    let refused = ui.ctx().data(|data| data.get_temp::<String>(refused_id));
    let t = crate::ui::tokens::Tokens::get(ui.ctx());
    let response = ui
        .scope(|ui| {
            if refused.is_some() {
                let stroke = egui::Stroke::new(1.0, t.color.err);
                let widgets = &mut ui.visuals_mut().widgets;
                widgets.inactive.bg_stroke = stroke;
                widgets.hovered.bg_stroke = stroke;
                widgets.active.bg_stroke = stroke;
                ui.visuals_mut().selection.stroke = stroke;
            }
            field(ui)
        })
        .inner;
    if let Some(reason) = &refused {
        ui.add(
            egui::Label::new(
                egui::RichText::new(reason)
                    .font(theme::sans(
                        crate::ui::tokens::FS_0,
                        theme::FontWeight::Regular,
                    ))
                    .color(t.color.err),
            )
            .wrap(),
        );
    }
    if response.changed() {
        ui.ctx().data_mut(|data| data.remove::<String>(refused_id));
    }
    response
}

/// Keep `draft` in the menu field `id` with `reason` under it, the menu
/// open, when what was typed there was refused.
pub(super) fn refuse_field(ui: &Ui, id: egui::Id, draft: String, reason: String) {
    ui.ctx().data_mut(|data| {
        data.insert_temp(id, draft);
        data.insert_temp(id.with("refused"), reason);
    });
}

/// Forget that what was typed in the menu field `id` was refused.
pub(super) fn forget_refusal(ui: &Ui, id: egui::Id) {
    ui.ctx()
        .data_mut(|data| data.remove::<String>(id.with("refused")));
}

/// The run operations on a run row's menu, above the details and the log.
/// What happened goes to the status bar, and why it could not to a notice.
pub fn run_menu(ui: &mut Ui, state: &mut ResultsParts<'_>, dataset: DatasetId) {
    let Ok(row) = run(state, dataset) else {
        return;
    };
    let shown = state
        .model
        .simulation
        .active_run()
        .map(|run| run.dataset_id)
        == Some(dataset);
    let (name, note, pinned) = (
        row.name().to_owned(),
        row.note.clone(),
        row.retention().is_pinned(),
    );
    let run_id = row.run_id;
    let states =
        rspice_app_workbench::workbench::docks::console::runs::saved_states(state.model, row);
    let could_save = row
        .analyses
        .iter()
        .any(|result| result.analysis_type == crate::state::AnalysisType::Transient);
    let kept_trials = row
        .facts
        .as_ref()
        .is_some_and(|facts| facts.monte_carlo.is_some());
    // A saved document shows its own run; Show goes back to the browser's
    // view of it.
    let in_view = crate::workbench::chrome::document_bar::results::active_result_document(
        state.results_reads(),
    ) == Some(crate::workbench::state::WorkspaceDocumentId::ResultDataset(
        dataset,
    ));
    let overlaid = state.model.simulation.is_dataset_overlaid(dataset);
    let release = pinned.then(|| release_refusal(state, row)).flatten();
    let mut said: Option<Result<String, String>> = None;

    if item(ui, "Show", in_view.then_some("Results shows this run.")) {
        said = crate::workbench::chrome::document_bar::results::show_run(state, dataset)
            .err()
            .map(|error| Err(format!("Could not show {name}: {error}")));
        ui.close();
    }
    let overlay_label = if overlaid {
        "Remove overlay"
    } else {
        "Overlay on the run shown"
    };
    if item(ui, overlay_label, shown.then_some("This is the run shown.")) {
        let enabled = state.model.simulation.toggle_dataset_overlay(dataset);
        said = Some(Ok(if enabled {
            format!("Overlaying {name} on the run shown.")
        } else {
            format!("Removed {name} from the run shown.")
        }));
        ui.close();
    }
    let kept = crate::workbench::documents::result_document::keeps_run_in_view(
        state.results_reads(),
        dataset,
    );
    if let Some(kept) = kept
        && item(
            ui,
            if kept {
                "Follow new runs"
            } else {
                "Keep in view"
            },
            None,
        )
    {
        crate::workbench::documents::result_document::switch_kept_in_view(state);
        ui.close();
    }
    ui.separator();
    let field = ui.id().with(("workbench.results.run-name", dataset));
    if let Some(draft) = committed_field(
        ui,
        field,
        &name,
        "Name",
        "Rename: type a name and press Enter",
    ) {
        match rename_run(state, dataset, &draft) {
            Ok(()) => {
                said = Some(Ok(format!("Renamed {name} to {}.", draft.trim())));
                ui.close();
            }
            Err(error) => refuse_field(ui, field, draft, error),
        }
    }
    let field = ui.id().with(("workbench.results.run-note", dataset));
    if let Some(draft) = committed_field(
        ui,
        field,
        &note,
        "Note",
        "Note: type a note and press Enter; an empty note removes it",
    ) {
        match write_run_note(state, dataset, &draft) {
            Ok(()) => {
                said = Some(Ok(if draft.trim().is_empty() {
                    format!("Removed the note on {name}.")
                } else {
                    format!("Noted {name}.")
                }));
                ui.close();
            }
            Err(error) => refuse_field(ui, field, draft, error),
        }
    }
    if item(ui, if pinned { "Unpin" } else { "Pin" }, release) {
        said = Some(set_run_pinned(state, dataset, !pinned).map(|()| {
            if pinned {
                format!("Unpinned {name}: retention may discard it.")
            } else {
                format!("Pinned {name}: retention never discards it.")
            }
        }));
        ui.close();
    }
    if kept_trials && item(ui, "Export kept trials\u{2026}", None) {
        if let Err(error) = export_kept_trials(ui.ctx(), state, dataset) {
            state.report_failure(KEPT_TRIALS_NOT_EXPORTED, error);
        }
        ui.close();
    }
    ui.separator();
    let mut file = None;
    match states.as_slice() {
        [] => {
            if could_save {
                item(ui, "Export state…", Some(NO_STATE));
            }
        }
        [only] => {
            if item(ui, "Export state…", None) {
                file = Some(StateFileAction::Export {
                    run: run_id,
                    result: only.result,
                });
            }
        }
        several => {
            rspice_ui_kit::widgets::menu_button(ui, "Export state", |ui| {
                for saved in several {
                    if item(ui, &format!("{}…", saved.label), None) {
                        file = Some(StateFileAction::Export {
                            run: run_id,
                            result: saved.result,
                        });
                    }
                }
            });
        }
    }
    if item(ui, "Import state…", None) {
        file = Some(StateFileAction::Import);
    }
    if let Some(action) = file {
        state.workbench.outbox.push(StateFile {
            ctx: ui.ctx().clone(),
            action,
        });
        ui.close();
    }
    ui.separator();
    let refusal = delete_refusal(state, dataset);
    if item(ui, "Delete run", refusal.as_deref()) {
        said = Some(delete_run(state, dataset));
        ui.close();
    }
    let held = state.model.simulation.retained.deleted_runs.len();
    if held > 0
        && item(
            ui,
            &format!("Restore deleted runs ({held})"),
            restore_refusal(&state.model.simulation),
        )
    {
        said = Some(restore_deleted_runs(state));
        ui.close();
    }
    if let Some(outcome) = said {
        let _ = state.workbench.report(outcome);
    }
}
