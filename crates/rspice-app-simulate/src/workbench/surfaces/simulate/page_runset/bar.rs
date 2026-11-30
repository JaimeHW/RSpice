//! The page's buttons in Simulate's bar: the run mode, then for sweeps and
//! corners Add row, Add corner, how the axes combine, Import… and Export…,
//! for Monte Carlo Add parameter, and for an optimization Add goal and Use
//! best values.

use egui::Ui;
use rspice_simulation_contract::run_set::{
    RunMode, RunSetAction, RunSetCompositionMode, RunSetDimensionKind, read_value,
};

use crate::ui::widgets::{Button, SegmentedWidth, menu_button, menu_radio_rows, segmented};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

use super::axes::{add_corner, select_axis};
use super::{commit_edit, commit_one, exchange, monte_carlo, optimization};

/// What was pressed in Simulate's bar for this page.
#[derive(Debug, Clone, Default)]
pub(crate) struct BarPresses {
    mode: Option<RunMode>,
    add: Option<AddRow>,
    add_corner: bool,
    combination: Option<RunSetCompositionMode>,
    import: bool,
    export: bool,
    /// Add goal, and where its button stands, for the new goal's picker.
    add_goal: Option<egui::Pos2>,
    use_best: bool,
    /// Add parameter, and where its button stands, for the new row's picker.
    add_parameter: Option<egui::Pos2>,
}

/// A row Add row adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AddRow {
    Temperature,
    /// The process section the model files are read at.
    ModelSection,
    /// The test's variable of this name.
    Variable(String),
    /// The design's independent source of this name.
    Source(String),
    /// The supply, applied to the design's source of this name.
    Supply(String),
}

/// How the bar's combination menu names each way the axes combine.
const COMBINATIONS: [(&str, RunSetCompositionMode); 2] = [
    ("Every combination", RunSetCompositionMode::Cartesian),
    ("Paired", RunSetCompositionMode::Zipped),
];

/// The page's buttons in Simulate's bar. Returns what was pressed, which
/// [`hold_presses`] keeps for the page to apply after its tables.
pub(crate) fn bar(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> BarPresses {
    let mut presses = BarPresses::default();
    ui.push_id("run-set-bar", |ui| {
        let mode = cx.model.sim_setup.run_set.mode;
        let mut chosen = RunMode::ALL
            .iter()
            .position(|held| *held == mode)
            .unwrap_or(0);
        let names = RunMode::ALL.map(RunMode::label);
        if segmented(
            ui,
            "simulate.run_set.mode",
            &names,
            &mut chosen,
            SegmentedWidth::Natural,
        ) {
            presses.mode = Some(RunMode::ALL[chosen]).filter(|picked| *picked != mode);
        }
        if mode == RunMode::Optimization {
            let add = Button::new("Add goal")
                .show(ui)
                .on_hover_text("Add a goal on one of the test's outputs.");
            if add.clicked() {
                presses.add_goal = Some(add.rect.left_bottom());
            }
            let best = optimization::has_best_values(cx.model);
            presses.use_best = Button::new("Use best values")
                .enabled(best)
                .show(ui)
                .on_hover_text(
                    "Write the best values the last optimization found into the variables.",
                )
                .on_disabled_hover_text("No optimization of this test has a best point yet.")
                .clicked();
            return;
        }
        if mode == RunMode::MonteCarlo {
            let add = Button::new("Add parameter").show(ui).on_hover_text(
                "Add a statistical parameter, picked from the bound model files or the test's \
                 variables.",
            );
            if add.clicked() {
                presses.add_parameter = Some(add.rect.left_bottom());
            }
            return;
        }
        let add = Button::new("Add row").menu().show(ui);
        egui::Popup::menu(&add).show(|ui| {
            presses.add = add_menu(ui, cx);
            if presses.add.is_some() {
                ui.close();
            }
        });
        presses.add_corner = Button::new("Add corner")
            .show(ui)
            .on_hover_text("Add a named corner: one value on each row, in a column of its own.")
            .clicked();
        let mode = cx.model.sim_setup.run_set.composition.mode;
        let chosen = COMBINATIONS
            .iter()
            .position(|(_, held)| *held == mode)
            .unwrap_or(0);
        let combine = Button::new(COMBINATIONS[chosen].0).menu().show(ui);
        egui::Popup::menu(&combine).show(|ui| {
            let names = COMBINATIONS.map(|(name, _)| name);
            if let Some(index) = menu_radio_rows(ui, &names, chosen, false) {
                presses.combination = Some(COMBINATIONS[index].1).filter(|picked| *picked != mode);
                ui.close();
            }
        });
        presses.import = Button::new("Import\u{2026}")
            .show(ui)
            .on_hover_text("Replace the rows and corners with the ones a CSV file lists.")
            .clicked();
        presses.export = Button::new("Export\u{2026}")
            .show(ui)
            .on_hover_text(
                "Write the rows and corners to a CSV file that Import\u{2026} reads back.",
            )
            .clicked();
    });
    presses
}

/// The Add row menu: temperature, a variable of the test, a source or the
/// supply of the design, and the model files' process section. A row the
/// run set holds only one of is offered until it has one.
fn add_menu(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> Option<AddRow> {
    let state = &cx.model.sim_setup.run_set;
    let addable = state.addable_kinds();
    let mut picked = None;
    if ui
        .add_enabled(
            addable.contains(&RunSetDimensionKind::Temperature),
            egui::Button::new("Temperature"),
        )
        .on_disabled_hover_text("The run set has a temperature row.")
        .clicked()
    {
        picked = Some(AddRow::Temperature);
    }
    let variables = variables(cx);
    let swept = |name: &str| {
        state.dimensions.iter().any(|dimension| {
            dimension
                .target
                .variable()
                .is_some_and(|held| held.eq_ignore_ascii_case(name))
        })
    };
    ui.add_enabled_ui(!variables.is_empty(), |ui| {
        menu_button(ui, "Variable\u{2026}", |ui| {
            for (name, _) in &variables {
                if ui
                    .add_enabled(!swept(name), egui::Button::new(name))
                    .on_disabled_hover_text(format!("{name} has a row."))
                    .clicked()
                {
                    picked = Some(AddRow::Variable(name.clone()));
                }
            }
        })
        .response
        .on_disabled_hover_text("Add a variable on the Variables page first.");
    });
    let sources = sources(cx);
    ui.add_enabled_ui(!sources.is_empty(), |ui| {
        menu_button(ui, "Source/supply\u{2026}", |ui| {
            let voltages = sources.iter().filter(|(_, voltage)| *voltage);
            ui.add_enabled_ui(addable.contains(&RunSetDimensionKind::Supply), |ui| {
                menu_button(ui, "Supply", |ui| {
                    for (name, _) in voltages {
                        if ui.button(name).clicked() {
                            picked = Some(AddRow::Supply(name.clone()));
                        }
                    }
                })
                .response
                .on_disabled_hover_text("The run set has a supply row.");
            });
            ui.separator();
            for (name, _) in &sources {
                if ui.button(name).clicked() {
                    picked = Some(AddRow::Source(name.clone()));
                }
            }
        })
        .response
        .on_disabled_hover_text("The design places no independent source.");
    });
    if ui
        .add_enabled(
            addable.contains(&RunSetDimensionKind::ProcessSection),
            egui::Button::new("Model section"),
        )
        .on_disabled_hover_text("The run set has a model section row.")
        .clicked()
    {
        picked = Some(AddRow::ModelSection);
    }
    picked
}

/// The test's variables, each with its value as written.
fn variables(cx: &Cx<'_, SimulateFeature>) -> Vec<(String, String)> {
    cx.model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .and_then(|plan| cx.model.workspace.content.plan_data(plan.id()))
        .map(|payload| {
            payload
                .design_variables
                .iter()
                .map(|variable| (variable.name.clone(), variable.expression.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The design's independent sources, each with whether it is a voltage
/// source, which a supply row may set.
fn sources(cx: &Cx<'_, SimulateFeature>) -> Vec<(String, bool)> {
    let (sources, _) = crate::simulation::placed_sources::whole_design_excitations(
        &cx.model.library_manager,
        &cx.model.workspace,
        &cx.model.schematic,
        cx.model.sim_setup.analysis_plan.as_ref(),
    );
    sources
        .into_iter()
        .map(|source| (source.reference, source.is_voltage))
        .collect()
}

/// Keep what was pressed in the bar for the page to apply after its tables
/// this frame.
pub(crate) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, presses: BarPresses) {
    cx.state.run_set.pressed = presses;
}

/// Apply what was pressed in the bar.
pub(super) fn apply(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>, presses: BarPresses) {
    if let Some(mode) = presses.mode {
        let _ = commit_one(cx, RunSetAction::SetMode(mode));
    }
    if let Some(at) = presses.add_goal {
        optimization::add_goal(cx, at);
    }
    if presses.use_best {
        optimization::use_best_values(cx);
    }
    if let Some(at) = presses.add_parameter {
        monte_carlo::add_parameter(cx, at);
    }
    if let Some(row) = presses.add {
        add_row(cx, row);
    }
    if presses.add_corner {
        add_corner(cx);
    }
    if let Some(mode) = presses.combination {
        let composition = cx.model.sim_setup.run_set.composition.with_mode(mode);
        let _ = commit_one(cx, RunSetAction::SetComposition(composition));
    }
    if presses.import {
        exchange::import_from_file(ctx, cx);
    }
    if presses.export {
        exchange::export_to_file(ctx, cx);
    }
}

/// Add `row` after the last row, named after what it sets, and select it,
/// as one step of Undo. A variable's row starts at the variable's value
/// where that is a number; a model section's row is named after the model
/// file when the test reads one.
pub(super) fn add_row(cx: &mut Cx<'_, SimulateFeature>, row: AddRow) {
    let kind = match &row {
        AddRow::Temperature => RunSetDimensionKind::Temperature,
        AddRow::ModelSection => RunSetDimensionKind::ProcessSection,
        AddRow::Variable(_) => RunSetDimensionKind::Parameter,
        AddRow::Source(_) => RunSetDimensionKind::Source,
        AddRow::Supply(_) => RunSetDimensionKind::Supply,
    };
    let value = match &row {
        AddRow::Variable(name) => variables(cx)
            .into_iter()
            .find(|(held, _)| held == name)
            .map(|(_, expression)| expression)
            .filter(|expression| read_value(expression, kind).is_ok()),
        _ => None,
    };
    let name = match &row {
        AddRow::Variable(name) | AddRow::Source(name) | AddRow::Supply(name) => Some(name.clone()),
        AddRow::ModelSection => Some(match cx.model.sim_setup.model_bindings.as_slice() {
            [only] => only.library_name.clone(),
            _ => "Model section".to_owned(),
        }),
        AddRow::Temperature => None,
    };
    let mut added = None;
    let landed = commit_edit(cx, |edit| {
        edit.apply(RunSetAction::AddDimension(kind))?;
        let id = edit
            .state()
            .dimensions
            .last()
            .map(|dimension| dimension.id.clone())
            .ok_or_else(|| "The run set added no row.".to_owned())?;
        if let AddRow::Variable(target) | AddRow::Source(target) | AddRow::Supply(target) = &row {
            edit.apply(RunSetAction::SetTarget {
                id: id.clone(),
                text: target.clone(),
            })?;
        }
        if let Some(name) = &name {
            edit.apply(RunSetAction::Rename {
                id: id.clone(),
                name: name.clone(),
            })?;
        }
        if let Some(value) = &value {
            edit.apply(RunSetAction::SetValues {
                id: id.clone(),
                text: value.clone(),
            })?;
        }
        let name = edit
            .state()
            .dimension(&id)
            .map_or_else(String::new, |dimension| dimension.name.clone());
        added = Some(id);
        Ok(format!("Added row {name}"))
    });
    if landed.is_ok() {
        select_axis(cx, added);
    }
}
