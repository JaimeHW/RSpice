//! The run set's pages' buttons in Simulate's bar: on Corners & sweeps
//! Add row, Add corner, the Row and Corner menus on the selected row and the
//! selected corner, how the axes combine, Import… and Export…, which fold
//! into the bar's More menu where it has no room for them; on Monte Carlo
//! Add parameter; on Optimization Add goal and Use best values. At the bar's
//! end, a page whose mode Run does not use says which it uses, beside the
//! one control that makes it this page's.

use egui::Ui;
use rspice_simulation_contract::run_set::{
    RunMode, RunSetAction, RunSetCompositionMode, RunSetDimensionKind, read_value,
};

use crate::state::SimulationPage;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens;
use crate::ui::widgets::{
    ActionPlace, Button, MenuRow, MenuRowReason, PAGE_BAR_GAP, bar_actions, bar_button, bar_menu,
    menu_button, pressed_while_disabled, refuse_press,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

use super::axes::{
    add_corner, add_corners_from_sections, duplicate_axis, duplicate_corner, move_axis, select_axis,
};
use super::{
    commit_edit, commit_one, exchange, leaves_an_analysis_nowhere, monte_carlo, optimization,
};

/// What was pressed in Simulate's bar for this page.
#[derive(Debug, Clone, Default)]
pub(crate) struct BarPresses {
    add: Option<AddRow>,
    /// The selected row, and whether it moves down rather than up.
    move_axis: Option<(String, bool)>,
    duplicate_axis: Option<String>,
    add_corner: bool,
    /// A model file, and the sections of it that each make a corner.
    from_sections: Option<(String, Vec<String>)>,
    /// The corner whose name opens for typing.
    rename_corner: Option<String>,
    duplicate_corner: Option<String>,
    delete_corner: Option<String>,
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
    /// The sections of the model file of this name.
    ModelFile(String),
    /// The test's variable of this name.
    Variable(String),
    /// The design's independent source of this name.
    Source(String),
    /// The supply, applied to the design's source of this name.
    Supply(String),
}

/// The actions of a run set of sweeps and corners, in their order on the
/// bar: the last folds first into the bar's More menu.
#[derive(Debug, Clone, Copy)]
enum SweepAction {
    AddRow,
    AddCorner,
    FromSections,
    Row,
    Corner,
    Combination,
    Import,
    Export,
}

const SWEEP_ACTIONS: [SweepAction; 8] = [
    SweepAction::AddRow,
    SweepAction::AddCorner,
    SweepAction::FromSections,
    SweepAction::Row,
    SweepAction::Corner,
    SweepAction::Combination,
    SweepAction::Import,
    SweepAction::Export,
];

/// How the bar's combination menu names each way the axes combine.
pub(super) const COMBINATIONS: [(&str, RunSetCompositionMode); 2] = [
    ("Every combination", RunSetCompositionMode::Cartesian),
    ("Paired", RunSetCompositionMode::Zipped),
];

/// What a page of the run set reports at its bar's end while Run uses
/// another mode, and the control that makes Run use this page's: "Run uses
/// Corners & sweeps" beside Use Monte Carlo. Nothing while Run uses it.
pub(crate) fn mode_note(page: SimulationPage, held: RunMode) -> Option<(String, String)> {
    let mode = page.run_mode()?;
    (mode != held).then(|| {
        (
            format!("Run uses {}", held.label()),
            format!("Use {}", mode.label()),
        )
    })
}

/// The page's buttons in Simulate's bar. Returns what was pressed, which
/// [`hold_presses`] keeps for the page to apply after its tables.
pub(crate) fn bar(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>, page: SimulationPage) -> BarPresses {
    let mut presses = BarPresses::default();
    ui.push_id("run-set-bar", |ui| {
        if page == SimulationPage::Optimization {
            let add = Button::new("Add goal")
                .unavailable(optimization::add_goal_refusal(cx.model))
                .show(ui)
                .on_hover_text("Add a goal on one of the test's outputs.");
            if cx.state.run_set.optimization.focus_add_goal {
                add.request_focus();
            }
            if add.clicked() {
                presses.add_goal = Some(add.rect.left_bottom());
            }
            let best = optimization::has_best_values(cx.model);
            presses.use_best = Button::new("Use best values")
                .unavailable(
                    (!best).then_some("No optimization of this test has a best point yet."),
                )
                .show(ui)
                .on_hover_text(
                    "Write the best values the last optimization found into the variables.",
                )
                .clicked();
            return;
        }
        if page == SimulationPage::MonteCarlo {
            let add = Button::new("Add parameter").show(ui).on_hover_text(
                "Add a statistical parameter, picked from the bound model files or the test's \
                 variables.",
            );
            if add.clicked() {
                presses.add_parameter = Some(add.rect.left_bottom());
            }
            return;
        }
        // The words saying Run uses another mode keep their room: the
        // actions that would reach under them fold into More first.
        let note = mode_note(page, cx.model.sim_setup.run_set.mode).map_or(0.0, |(note, _)| {
            let font = theme::mono(tokens::FS_0, FontWeight::Regular);
            let words = ui
                .painter()
                .layout_no_wrap(note, font, egui::Color32::PLACEHOLDER)
                .size()
                .x;
            words + PAGE_BAR_GAP
        });
        ui.scope(|ui| {
            ui.set_max_width((ui.available_width() - note).max(0.0));
            bar_actions(
                ui,
                "run-set-actions",
                &SWEEP_ACTIONS,
                |ui, action, place| {
                    sweep_action(ui, place, action, cx, &mut presses);
                },
            );
        });
    });
    presses
}

/// One of a sweeps and corners run set's actions, where `place` puts it.
fn sweep_action(
    ui: &mut Ui,
    place: ActionPlace,
    action: SweepAction,
    cx: &Cx<'_, SimulateFeature>,
    presses: &mut BarPresses,
) {
    match action {
        SweepAction::AddRow => {
            bar_menu(ui, place, "Add row", None, |ui| {
                presses.add = add_menu(ui, cx);
                if presses.add.is_some() {
                    ui.close();
                }
            });
        }
        SweepAction::AddCorner => {
            presses.add_corner |= bar_hover(
                bar_button(ui, place, "Add corner", None),
                place,
                "Add a named corner: one value on each row, in a column of its own.",
            )
            .clicked();
        }
        SweepAction::FromSections => from_sections_menu(ui, place, cx, presses),
        SweepAction::Row => row_menu(ui, place, cx, presses),
        SweepAction::Corner => corner_menu(ui, place, cx, presses),
        SweepAction::Combination => {
            let mode = cx.model.sim_setup.run_set.composition.mode;
            let chosen = COMBINATIONS
                .iter()
                .position(|(_, held)| *held == mode)
                .unwrap_or(0);
            bar_menu(ui, place, COMBINATIONS[chosen].0, None, |ui| {
                // A combination greyed where it would leave an analysis
                // running nowhere, saying why beside it.
                let composition = &cx.model.sim_setup.run_set.composition;
                for (index, (name, held)) in COMBINATIONS.iter().enumerate() {
                    let refusal = (*held != mode)
                        .then(|| {
                            leaves_an_analysis_nowhere(
                                cx.model,
                                [RunSetAction::SetComposition(composition.with_mode(*held))],
                            )
                        })
                        .flatten();
                    let row = MenuRow::radio(name, index == chosen)
                        .enabled(refusal.is_none())
                        .show(ui);
                    match refusal {
                        Some(why) => {
                            if pressed_while_disabled(ui, &row) {
                                refuse_press(ui.ctx(), &why);
                            }
                            row.menu_row_reason(why.as_str());
                        }
                        None if row.clicked() => {
                            presses.combination = Some(*held).filter(|picked| *picked != mode);
                            ui.close();
                        }
                        None => {}
                    }
                }
            });
        }
        SweepAction::Import => {
            presses.import |= bar_hover(
                bar_button(ui, place, "Import\u{2026}", None),
                place,
                "Replace the rows and corners with the ones a CSV file lists.",
            )
            .clicked();
        }
        SweepAction::Export => {
            presses.export |= bar_hover(
                bar_button(ui, place, "Export\u{2026}", None),
                place,
                "Write the rows and corners to a CSV file that Import\u{2026} reads back.",
            )
            .clicked();
        }
    }
}

/// What an action says while the pointer rests on it, on the bar. A row of
/// the More menu says its label alone, so no hover covers the row under it.
fn bar_hover(response: egui::Response, place: ActionPlace, text: &str) -> egui::Response {
    match place {
        ActionPlace::Bar => response.on_hover_text(text),
        ActionPlace::Menu => response,
    }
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
        .menu_row_reason("There is a temperature row already.")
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
                    .menu_row_reason(format!("{name} has a row."))
                    .clicked()
                {
                    picked = Some(AddRow::Variable(name.clone()));
                }
            }
        })
        .response
        .menu_row_reason("Add a variable on the Variables page first.");
    });
    let sources = super::axis_sources(cx.model);
    ui.add_enabled_ui(!sources.is_empty(), |ui| {
        menu_button(ui, "Source/supply\u{2026}", |ui| {
            let voltages = sources
                .iter()
                .filter(|source| source.voltage)
                .collect::<Vec<_>>();
            // Supply opens on the voltage sources a supply row may scale, and
            // is offered only while one can be added: a test has one supply
            // row, which the table already shows, and a submenu over no
            // voltage source would open on nothing.
            if addable.contains(&RunSetDimensionKind::Supply) && !voltages.is_empty() {
                menu_button(ui, "Supply", |ui| {
                    for source in voltages {
                        if source_row(ui, source, source.supply_refusal.as_deref()) {
                            picked = Some(AddRow::Supply(source.reference.clone()));
                        }
                    }
                });
                ui.separator();
            }
            for source in &sources {
                if source_row(ui, source, source.source_refusal.as_deref()) {
                    picked = Some(AddRow::Source(source.reference.clone()));
                }
            }
        })
        .response
        .menu_row_reason("The design places no independent source.");
    });
    // One row per model file: each steps the sections of its own file. The
    // menu lists the files the run set checks a row against, so a file it
    // would refuse is greyed with the reason it gives.
    let targets = super::run_set_targets(cx.model);
    let files = targets.model_files.clone().unwrap_or_default();
    ui.add_enabled_ui(!files.is_empty(), |ui| {
        menu_button(ui, "Model sections\u{2026}", |ui| {
            for file in &files {
                let has_row = state.dimensions.iter().any(|dimension| {
                    dimension
                        .target
                        .model_file()
                        .is_some_and(|held| held.eq_ignore_ascii_case(&file.name))
                });
                let refusal = targets
                    .model_file_named(&file.name)
                    .err()
                    .or_else(|| has_row.then(|| format!("{} has a row.", file.name)));
                let row = ui.add_enabled(refusal.is_none(), egui::Button::new(file.name.as_str()));
                let row = match refusal {
                    Some(reason) => row.menu_row_reason(reason),
                    None => row,
                };
                if row.clicked() {
                    picked = Some(AddRow::ModelFile(file.name.clone()));
                }
            }
        })
        .response
        .menu_row_reason("The test reads no model file.");
    });
    picked
}

/// The test's variables, each with its value as written.
fn variables(cx: &Cx<'_, SimulateFeature>) -> Vec<(String, String)> {
    cx.model
        .test_variables()
        .iter()
        .map(|variable| (variable.name.clone(), variable.expression.clone()))
        .collect()
}

/// One source's row of the Source or Supply menu, listed by its occurrence
/// and greyed with `refusal` when a row cannot set it. Whether it was taken.
fn source_row(ui: &mut Ui, source: &super::AxisSource, refusal: Option<&str>) -> bool {
    let row = ui.add_enabled(refusal.is_none(), egui::Button::new(source.label.as_str()));
    match refusal {
        Some(reason) => row.menu_row_reason(reason).clicked(),
        None => row.clicked(),
    }
}

/// Keep what was pressed in the bar for the page to apply after its tables
/// this frame.
pub(crate) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, presses: BarPresses) {
    cx.state.run_set.pressed = presses;
    cx.state.run_set.optimization.focus_add_goal = false;
}

/// A command row of the Row and Corner menus. Greyed, it says why on its
/// hover and, pressed, on the status bar.
fn menu_command(ui: &mut Ui, label: &str, unavailable: Option<&str>) -> bool {
    let response = ui.add_enabled(unavailable.is_none(), egui::Button::new(label));
    let Some(reason) = unavailable else {
        return response.clicked();
    };
    if pressed_while_disabled(ui, &response) {
        refuse_press(ui.ctx(), reason);
    }
    response.menu_row_reason(reason);
    false
}

/// Row: Move up, Move down and Duplicate, on the selected row.
fn row_menu(
    ui: &mut Ui,
    place: ActionPlace,
    cx: &Cx<'_, SimulateFeature>,
    presses: &mut BarPresses,
) {
    let state = &cx.model.sim_setup.run_set;
    let axis = cx
        .state
        .selected_run_set_dimension
        .as_deref()
        .and_then(|id| state.index_of(id).map(|index| (id, index)));
    let unavailable = axis.is_none().then_some("Select a row first.");
    let button = bar_menu(ui, place, "Row", unavailable, |ui| {
        let Some((id, index)) = axis else {
            return;
        };
        let first = (index == 0).then_some("The selected row is already the first.");
        let last = (index + 1 >= state.dimensions.len())
            .then_some("The selected row is already the last.");
        if menu_command(ui, "Move up", first) {
            presses.move_axis = Some((id.to_owned(), false));
        }
        if menu_command(ui, "Move down", last) {
            presses.move_axis = Some((id.to_owned(), true));
        }
        if menu_command(ui, "Duplicate", None) {
            presses.duplicate_axis = Some(id.to_owned());
        }
        if presses.move_axis.is_some() || presses.duplicate_axis.is_some() {
            ui.close();
        }
    });
    let _ = bar_hover(button, place, "Move or copy the selected row.");
}

/// Corner: Rename, Duplicate and Delete, on the corner whose column holds
/// the selected cell.
fn corner_menu(
    ui: &mut Ui,
    place: ActionPlace,
    cx: &Cx<'_, SimulateFeature>,
    presses: &mut BarPresses,
) {
    let corner = super::axes::selected_corner(cx);
    let unavailable = corner
        .is_none()
        .then_some("Select a cell in a corner's column first.");
    let button = bar_menu(ui, place, "Corner", unavailable, |ui| {
        let Some(corner) = corner else {
            return;
        };
        if menu_command(ui, "Rename", None) {
            presses.rename_corner = Some(corner.clone());
        }
        if menu_command(ui, "Duplicate", None) {
            presses.duplicate_corner = Some(corner.clone());
        }
        ui.separator();
        let refusal = leaves_an_analysis_nowhere(
            cx.model,
            [RunSetAction::RemoveCorner { id: corner.clone() }],
        );
        if menu_command(ui, "Delete", refusal.as_deref()) {
            presses.delete_corner = Some(corner.clone());
        }
        if presses.rename_corner.is_some()
            || presses.duplicate_corner.is_some()
            || presses.delete_corner.is_some()
        {
            ui.close();
        }
    });
    let _ = bar_hover(button, place, "Rename, copy or delete the selected corner.");
}

/// Add corners from sections: a submenu for each model file the test reads,
/// greyed with the reason the run set gives where a row cannot step it,
/// holding every section of the file at once and then each section alone.
/// Each section picked makes a corner named after it that reads it.
fn from_sections_menu(
    ui: &mut Ui,
    place: ActionPlace,
    cx: &Cx<'_, SimulateFeature>,
    presses: &mut BarPresses,
) {
    let targets = super::run_set_targets(cx.model);
    let files = targets.model_files.clone().unwrap_or_default();
    let unavailable = files
        .iter()
        .all(|file| file.sections.is_empty())
        .then_some("The test reads no model file with sections.");
    let button = bar_menu(ui, place, "Add corners from sections", unavailable, |ui| {
        for file in &files {
            let refusal = targets.model_file_named(&file.name).err();
            ui.add_enabled_ui(refusal.is_none(), |ui| {
                let row = menu_button(ui, file.name.as_str(), |ui| {
                    let every = format!("Every section ({})", file.sections.len());
                    if menu_command(ui, &every, None) {
                        presses.from_sections = Some((file.name.clone(), file.sections.clone()));
                    }
                    ui.separator();
                    // As tall as the room under its top, scrolling when the file
                    // has more sections than that.
                    let room = ui.ctx().content_rect().bottom()
                        - ui.next_widget_position().y
                        - 2.0 * ui.spacing().interact_size.y;
                    crate::ui::widgets::menu_scroll_area(room, room)
                        .id_salt(("run-set-from-sections", &file.name))
                        .show(ui, |ui| {
                            for section in &file.sections {
                                if menu_command(ui, section, None) {
                                    presses.from_sections =
                                        Some((file.name.clone(), vec![section.clone()]));
                                }
                            }
                        });
                })
                .response;
                if let Some(reason) = &refusal {
                    row.menu_row_reason(reason.as_str());
                }
            });
        }
        if presses.from_sections.is_some() {
            ui.close();
        }
    });
    let _ = bar_hover(
        button,
        place,
        "Add a corner for each section picked of a model file, reading that section.",
    );
}

/// Apply what was pressed in the bar.
pub(super) fn apply(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>, presses: BarPresses) {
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
    if let Some((axis, down)) = presses.move_axis {
        move_axis(cx, &axis, down);
    }
    if let Some(axis) = presses.duplicate_axis {
        duplicate_axis(cx, &axis);
    }
    if presses.add_corner {
        add_corner(cx);
    }
    if let Some((file, sections)) = presses.from_sections {
        add_corners_from_sections(cx, &file, &sections);
    }
    if let Some(corner) = presses.rename_corner {
        super::axes::open_cell(cx, super::axes::Place::Head { corner });
    }
    if let Some(corner) = presses.duplicate_corner {
        duplicate_corner(cx, &corner);
    }
    if let Some(id) = presses.delete_corner {
        let _ = commit_one(cx, RunSetAction::RemoveCorner { id });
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

/// The temperatures a new Temperature row starts at: `nominal`, the test's
/// own, which makes one of the points the nominal one, between -40 and
/// 125 °C.
fn first_temperatures(nominal: f64) -> String {
    let mut values = vec![-40.0, nominal, 125.0];
    values.sort_by(f64::total_cmp);
    values.dedup();
    values
        .iter()
        .map(f64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Add `row` after the last row, named after what it sets, and select it,
/// as one step of Undo. The row starts at what the test runs today: a
/// temperature row at -40, the test's own temperature and 125 °C, a
/// variable's or a source's at its value and a supply's at its voltage and
/// 10 % either side, where that is one number. A model file's row is named
/// after the file and starts at every section the file declares.
pub(super) fn add_row(cx: &mut Cx<'_, SimulateFeature>, row: AddRow) {
    let kind = match &row {
        AddRow::Temperature => RunSetDimensionKind::Temperature,
        AddRow::ModelFile(_) => RunSetDimensionKind::ModelSection,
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
        AddRow::Source(name) | AddRow::Supply(name) => {
            super::sources::first_values(cx.model, name, kind)
        }
        AddRow::Temperature => Some(first_temperatures(
            cx.model.sim_setup.reference_pvt.temperature_celsius,
        )),
        AddRow::ModelFile(_) => None,
    };
    let name = match &row {
        AddRow::Variable(name)
        | AddRow::Source(name)
        | AddRow::Supply(name)
        | AddRow::ModelFile(name) => Some(name.clone()),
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
            .ok_or_else(|| "No row was added.".to_owned())?;
        if let AddRow::Variable(target)
        | AddRow::Source(target)
        | AddRow::Supply(target)
        | AddRow::ModelFile(target) = &row
        {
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
