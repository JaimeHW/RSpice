//! Setup of this run: the setup a run ran set beside its test as it is now,
//! in one table grouped by page, and Restore this setup, which gives the
//! test the run's setup back as one step of Undo. The view itself changes
//! nothing; the design is never part of it.

use std::collections::HashMap;

use egui::{Align, Layout, Ui};
use rspice_simulation_contract::setup_compare::{
    GROUPS, SettingRow, SetupSide, Standing, setting_rows,
};

use crate::product::RunId;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, Group, RowKey, TABLE_EDGE_INSET, TableState, TextRun,
    fitted_standard_width,
};
use crate::ui::widgets::{
    Button, DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize, Problem, SegmentedWidth,
    problem_line, segmented,
};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::{RunSetupDraft, SimulationWorkflowDialog};

use super::tests_compare::{analysis_line, analysis_runs, setup_of};

/// The filter's choices; the first is where the view opens.
const SHOWN: [&str; 2] = ["Only differences", "All"];

/// Open Setup of this run on the run `run`, or say on the status bar why
/// it has none.
pub(crate) fn open(cx: &mut Cx<'_, SimulateFeature>, run: RunId) {
    match cx.model.run_setup(run) {
        Ok(_) => {
            cx.state.simulation_workflow =
                Some(SimulationWorkflowDialog::RunSetup(RunSetupDraft {
                    run,
                    all: false,
                }));
        }
        Err(refusal) => cx.wb.prompt(refusal),
    }
}

/// What the view reads of a run and its test.
struct Reading {
    /// The run, by its name.
    name: String,
    rows: Vec<SettingRow>,
    /// The run's test has been deleted: there is no "Now" to set beside it.
    gone: bool,
    /// Why Restore this setup cannot act now, if it cannot.
    refusal: Option<String>,
    /// The design differs from the one the run ran, where that can be said.
    design_changed: bool,
    /// Each analysis's settings line, as both setups read, with its values
    /// set apart from the units and marks around them.
    lines: HashMap<String, Vec<TextRun>>,
}

fn read(model: &Model, draft: &RunSetupDraft) -> Result<Reading, String> {
    let (name, ran) = model.run_setup(draft.run)?;
    let now = setup_of(model, ran.test()).ok();
    let silent = |_: &str| None;
    let rows = setting_rows(
        &SetupSide {
            setup: &ran,
            value: &silent,
        },
        &SetupSide {
            setup: now.as_ref().unwrap_or(&ran),
            value: &silent,
        },
        &analysis_line,
        draft.all || now.is_none(),
    );
    let mut lines = HashMap::new();
    for setup in std::iter::once(&ran).chain(now.as_ref()) {
        let reference = setup.document.reference_pvt.temperature_celsius;
        for instance in setup.document.analysis_plan.instances() {
            let runs = analysis_runs(instance, reference);
            lines.insert(runs.iter().map(TextRun::text).collect(), runs);
        }
    }
    Ok(Reading {
        name,
        rows,
        lines,
        gone: now.is_none(),
        refusal: model.run_setup_restore_refusal(draft.run),
        design_changed: model.design_changed_since(draft.run) == Some(true),
    })
}

/// The reason a row's setting differs, as its "Now" cell ends on it.
const fn reason(standing: Standing) -> Option<&'static str> {
    match standing {
        Standing::Same => None,
        Standing::Changed => Some("changed"),
        Standing::OnlyFirst => Some("removed since"),
        Standing::OnlySecond => Some("added since"),
    }
}

/// Give the test the run `run`'s setup back, its open drafts landing first
/// as opening a test lands them, and say what happened.
fn restore(cx: &mut Cx<'_, SimulateFeature>, run: RunId) {
    if super::drafts::commit_open_drafts(cx).is_err() {
        return;
    }
    let open = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id());
    match cx.model.restore_run_setup(run) {
        Ok(said) => {
            let reopened = cx
                .model
                .sim_setup
                .stable_analysis_plan()
                .ok()
                .map(|plan| plan.id());
            if reopened == open {
                crate::workbench::simulate::invalidate_preflight(cx);
            } else {
                super::tests_list::opened(cx);
            }
            cx.wb.prompt(said);
        }
        Err(refusal) => cx.wb.prompt(refusal),
    }
}

/// The Setup of this run view over `draft`.
pub(crate) fn run_setup_dialog(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    mut draft: RunSetupDraft,
) {
    let reading = match read(cx.model, &draft) {
        Ok(reading) => reading,
        Err(refusal) => {
            // The run left the history while its view was open.
            cx.state.simulation_workflow = None;
            cx.wb.prompt(refusal);
            return;
        }
    };
    let mut restore_pressed = false;
    let choice = Dialog::new(format!("Setup of {}", reading.name), "Close")
        .size(DialogSize::SimulationWorkflow)
        .description("Shows the settings this run ran with beside its test's settings now.")
        // As tall as the window allows whichever the filter shows, so the
        // bar stays where it is and the list scrolls inside the table.
        .fill_available_height()
        .manual_body_scroll()
        .flush_body()
        .hint("A run keeps its test's setup, not the design; restoring leaves the design as it is.")
        .note_only_footer()
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            inset(ui, |ui| {
                let mut shown = usize::from(draft.all);
                if !reading.gone
                    && segmented(
                        ui,
                        "simulate.run_setup.shown",
                        &SHOWN,
                        &mut shown,
                        SegmentedWidth::Natural,
                    )
                {
                    draft.all = shown == 1;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = Button::new("Restore this setup")
                        .enabled(reading.refusal.is_none())
                        .show(ui);
                    let button = match &reading.refusal {
                        Some(refusal) => button.on_disabled_hover_text(refusal),
                        None => button.on_hover_text(
                            "Sets the test as this run ran it, as one step Undo takes back. \
                             The design is left as it is.",
                        ),
                    };
                    restore_pressed = button.clicked();
                });
            });
            if reading.gone {
                inset(ui, |ui| {
                    problem_line(
                        ui,
                        Problem::Warning,
                        "The test that made this run has been deleted.",
                    );
                });
            }
            if reading.design_changed {
                inset(ui, |ui| {
                    problem_line(
                        ui,
                        Problem::Warning,
                        "The design has changed since this run.",
                    );
                });
            }
            setup_table(ui, &reading);
            // The body fills the surface, so the footer stands at its foot
            // however few rows there are.
            let rest = egui::vec2(ui.available_width(), ui.available_height().max(0.0));
            ui.allocate_space(rest);
        });
    if restore_pressed {
        restore(cx, draft.run);
    }
    cx.state.simulation_workflow = match choice {
        DialogChoice::Primary | DialogChoice::Ghost | DialogChoice::Cancelled => None,
        DialogChoice::None | DialogChoice::Secondary => {
            Some(SimulationWorkflowDialog::RunSetup(draft))
        }
    };
}

/// `body` in a row on the dialog's inset, as its title and footer sit.
fn inset(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let edge = DIALOG_BODY_INSET as i8;
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(edge, edge))
        .show(ui, |ui| {
            ui.horizontal(body);
        });
}

/// The settings in one table, a band per page that has any: the run's
/// value, the test's now, and why they differ where they do.
fn setup_table(ui: &mut Ui, reading: &Reading) {
    if reading.rows.is_empty() {
        inset(ui, |ui| {
            ui.label(format!("The test is set as {} ran it.", reading.name));
        });
        return;
    }
    let value = |value: &Option<String>, absent: &'static str| match value.as_deref() {
        None => Cell::faint(absent),
        Some(text) => reading
            .lines
            .get(text)
            .map_or_else(|| Cell::text(text), |runs| Cell::runs(runs.clone())),
    };
    let rows = reading
        .rows
        .iter()
        .map(|row| {
            let mut cells = vec![
                Cell::text(row.setting.as_str()),
                value(&row.first, "Not in this run"),
            ];
            if !reading.gone {
                let now = value(&row.second, "Not in the test");
                cells.push(match reason(row.standing()) {
                    Some(reason) => now.state(reason, None),
                    None => now,
                });
            }
            cells
        })
        .collect::<Vec<_>>();
    // Each column as wide as what it holds, the last taking the rest; where
    // the two values do not fit side by side, they share the room equally.
    // The first column's words keep the table's edge inset from its side.
    let inset_extra = TABLE_EDGE_INSET - CELL_PAD;
    let fitted = |head: &str, column: usize| {
        fitted_standard_width(ui, head, rows.iter().map(|row| &row[column]))
    };
    let setting = fitted("Setting", 0) + inset_extra;
    let room = (ui.available_width() - setting).max(0.0);
    let mut columns = vec![Column::words("Setting", setting)];
    if reading.gone {
        columns.push(Column::name("This run", fitted("This run", 1).min(room)));
    } else {
        let (ran, now) = (fitted("This run", 1), fitted("Now", 2));
        let ran = if ran + now <= room { ran } else { room / 2.0 };
        columns.push(Column::words("This run", ran));
        columns.push(Column::name("Now", now.min(room - ran)));
    }
    let groups = GROUPS
        .iter()
        .enumerate()
        .filter_map(|(group, label)| {
            reading
                .rows
                .iter()
                .position(|row| row.group == group)
                .map(|first_row| Group::new(*label, first_row))
        })
        .collect::<Vec<_>>();
    // The row the reader picked stays lit while the view is open, found
    // again by its page and setting when the filter changes the rows.
    let keys = reading
        .rows
        .iter()
        .map(|row| RowKey::Text(format!("{}:{}", row.group, row.setting)))
        .collect::<Vec<_>>();
    let id = egui::Id::new("simulate.run_setup.settings");
    let mut state = ui
        .ctx()
        .data(|data| data.get_temp::<TableState>(id))
        .unwrap_or_default();
    DataTable::new("simulate.run_setup.settings", &columns, rows.len())
        .groups(&groups)
        .standard_rows()
        .state(&mut state)
        .keys(&keys)
        .max_height(ui.available_height())
        .show(ui, |row| rows[row].clone());
    ui.ctx().data_mut(|data| data.insert_temp(id, state));
}
