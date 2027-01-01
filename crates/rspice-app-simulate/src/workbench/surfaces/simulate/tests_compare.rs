//! Compare: every setting two tests set differently, side by side in one
//! table grouped by the page it is set on, as
//! [`setup_compare`](rspice_simulation_contract::setup_compare) reads two
//! setups. Settings both tests set alike are not listed, and no difference
//! is left out.

use egui::Ui;

use crate::product::SimulationPlanId;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, Group, TABLE_EDGE_INSET, TextRun, fitted_standard_width,
};
use crate::ui::widgets::{DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize, select};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::{CompareTestsDraft, SimulationWorkflowDialog};

#[cfg(test)]
mod tests;

use rspice_simulation_contract::plan_model::AnalysisInstance;
use rspice_simulation_contract::run_setup::TestSetup;
pub(crate) use rspice_simulation_contract::setup_compare::{GROUPS, SettingRow as Difference};
use rspice_simulation_contract::setup_compare::{SetupSide, setting_rows};

/// The test `id`'s setup as it stands, the open test or one the list keeps.
pub(crate) fn setup_of(model: &Model, id: SimulationPlanId) -> Result<TestSetup, String> {
    TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        id,
    )
}

/// One line of an analysis's settings, as the Analyses page shows it.
pub(crate) fn analysis_line(instance: &AnalysisInstance, setup: &TestSetup) -> String {
    analysis_runs(instance, setup)
        .iter()
        .map(TextRun::text)
        .collect()
}

/// [`analysis_line`], its values set apart from the units and marks
/// around them.
pub(crate) fn analysis_runs(instance: &AnalysisInstance, setup: &TestSetup) -> Vec<TextRun> {
    super::analysis_settings_runs(instance.draft(), &|name| {
        setup
            .variables()
            .iter()
            .any(|variable| variable.name.eq_ignore_ascii_case(name))
    })
}

/// Every setting the tests `first` and `second` set differently, grouped
/// by page in [`GROUPS`] order and, within a page, in the first test's
/// order with what only the second has after it.
pub(crate) fn test_differences(
    model: &Model,
    first: SimulationPlanId,
    second: SimulationPlanId,
) -> Result<Vec<Difference>, String> {
    let first = setup_of(model, first)?;
    let second = setup_of(model, second)?;
    let silent = |_: &str| None;
    Ok(setting_rows(
        &SetupSide {
            setup: &first,
            value: &silent,
            stimulus: &|choice| model.choice_names(choice),
            outside: &|identity| model.name_outside_a_setup(identity),
        },
        &SetupSide {
            setup: &second,
            value: &silent,
            stimulus: &|choice| model.choice_names(choice),
            outside: &|identity| model.name_outside_a_setup(identity),
        },
        &analysis_line,
        false,
    ))
}

/// Open Compare on `first` beside the test after it in the list, or the
/// one before when it is the last.
pub(crate) fn open_compare(cx: &mut Cx<'_, SimulateFeature>, first: SimulationPlanId) {
    let order = cx.model.sim_setup.plan_order();
    let at = order.iter().position(|id| *id == first).unwrap_or_default();
    let second = order
        .get(at + 1)
        .or_else(|| at.checked_sub(1).and_then(|before| order.get(before)))
        .copied()
        .unwrap_or(first);
    cx.state.simulation_workflow =
        Some(SimulationWorkflowDialog::CompareTests(CompareTestsDraft {
            first,
            second,
        }));
}

/// The Compare dialog over `draft`.
pub(crate) fn compare_dialog(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    mut draft: CompareTestsDraft,
) {
    let order = cx.model.sim_setup.plan_order();
    let names = order
        .iter()
        .map(|id| {
            cx.model
                .sim_setup
                .plan_name(*id)
                .map_or_else(String::new, ToString::to_string)
        })
        .collect::<Vec<_>>();
    let name_of = |id: SimulationPlanId| {
        order
            .iter()
            .position(|other| *other == id)
            .map(|at| names[at].clone())
    };
    let (Some(first_name), Some(second_name)) = (name_of(draft.first), name_of(draft.second))
    else {
        cx.state.simulation_workflow = None;
        return;
    };
    let compared = test_differences(cx.model, draft.first, draft.second);
    // The table runs edge to edge under the band of pickers; the header's
    // close control and Escape dismiss it.
    let choice = Dialog::new("Compare tests", "Close")
        .size(DialogSize::SimulationWorkflow)
        .hint("Settings that match are not listed.")
        .flush_body()
        .overlay_scrollbar()
        .note_only_footer()
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            inset(ui, |ui| {
                // Each picker as wide as the longest test name with room for
                // its arrow; the two never more than share the band.
                let font = egui::TextStyle::Body.resolve(ui.style());
                let widest = names
                    .iter()
                    .map(|name| {
                        ui.painter()
                            .layout_no_wrap(name.clone(), font.clone(), egui::Color32::WHITE)
                            .size()
                            .x
                    })
                    .fold(0.0_f32, f32::max);
                let width = (widest + PICKER_ROOM).clamp(120.0, ui.available_width() / 2.5);
                ui.label(egui::RichText::new("Compare").weak());
                if let Some(at) = select(
                    ui,
                    "simulate.compare.first",
                    "First test",
                    &first_name,
                    &names,
                    width,
                ) {
                    draft.first = order[at];
                }
                ui.label(egui::RichText::new("with").weak());
                if let Some(at) = select(
                    ui,
                    "simulate.compare.second",
                    "Second test",
                    &second_name,
                    &names,
                    width,
                ) {
                    draft.second = order[at];
                }
            });
            match &compared {
                Ok(differences) => {
                    differences_table(ui, differences, (&first_name, &second_name));
                }
                Err(error) => inset(ui, |ui| {
                    ui.label(error.as_str());
                }),
            }
        });
    cx.state.simulation_workflow = match choice {
        DialogChoice::Primary | DialogChoice::Ghost | DialogChoice::Cancelled => None,
        DialogChoice::None | DialogChoice::Secondary => {
            Some(SimulationWorkflowDialog::CompareTests(draft))
        }
    };
}

/// What a picker needs beside its value's words: its padding and its arrow.
const PICKER_ROOM: f32 = 48.0;

/// `body` in a row on the dialog's inset, as its title and footer sit.
fn inset(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let edge = DIALOG_BODY_INSET as i8;
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(edge, edge))
        .show(ui, |ui| {
            ui.horizontal(body);
        });
}

/// The differences in one table, a band per page that has any.
fn differences_table(ui: &mut Ui, differences: &[Difference], (first, second): (&str, &str)) {
    if differences.is_empty() {
        inset(ui, |ui| {
            ui.label("The two tests set everything alike.");
        });
        return;
    }
    let value = |value: &Option<String>| {
        value
            .as_deref()
            .map_or_else(|| Cell::faint("Not in this test"), Cell::text)
    };
    let rows = differences
        .iter()
        .map(|difference| {
            [
                Cell::text(difference.setting.as_str()),
                value(&difference.first),
                value(&difference.second),
            ]
        })
        .collect::<Vec<_>>();
    // Each column as wide as what it holds; the second test's takes the rest.
    // The first column's words keep the table's edge inset from its side,
    // which is wider than the cell padding a fitted width allows for.
    let inset_extra = TABLE_EDGE_INSET - CELL_PAD;
    let fitted = |head: &str, column: usize| {
        fitted_standard_width(ui, head, rows.iter().map(|row| &row[column]))
    };
    let columns = [
        Column::words("Setting", fitted("Setting", 0) + inset_extra),
        Column::words(first, fitted(first, 1)),
        Column::name(second, fitted(second, 2)),
    ];
    let groups = GROUPS
        .iter()
        .enumerate()
        .filter_map(|(group, label)| {
            differences
                .iter()
                .position(|difference| difference.group == group)
                .map(|first_row| Group::new(*label, first_row))
        })
        .collect::<Vec<_>>();
    DataTable::new("simulate.compare.differences", &columns, differences.len())
        .groups(&groups)
        .standard_rows()
        .max_height(ui.available_height())
        .show(ui, |row| rows[row].to_vec());
}
