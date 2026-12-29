//! Simulate's one bar, over every page: the test and the design it runs,
//! the page's own action, and the hop to the test's last run. Over the bar,
//! the band of a run held for memory or for disk space, and of a run paused
//! for disk space.

use super::*;
use egui::RichText;
use rspice_simulation_contract::design_configuration::DesignConfiguration;
use rspice_ui_kit::widgets::{PageBar, select, select_width};

/// The band of the plan's run held because it needs more memory than the
/// machine has free, and what the reader answers there. Nothing while no
/// run is held.
pub(super) fn memory_band(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let answer = rspice_app_workbench::workbench::surfaces::memory_bands::held_run(
        ui,
        cx.runs,
        cx.wb.messages(),
        rspice_simulation::execution::run_memory::RunOf::Design,
    );
    match answer {
        Some(crate::ui::widgets::HeldRunAnswer::RunAnyway) => cx
            .wb
            .outbox
            .push(crate::workbench::framework::requests::RunPlanAnyway),
        Some(crate::ui::widgets::HeldRunAnswer::Stop) => cx.execute(ids::STOP_SIMULATION),
        None => {}
    }
    disk_band(ui, cx);
    pause_band(ui, cx);
}

/// The band of the plan's run held because it may write more than its
/// results drive has above the reserve, and what the reader answers there.
/// Nothing while no run is held for it.
fn disk_band(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(warning) = cx.runs.preflight.held_for_disk.clone() else {
        return;
    };
    let answer = crate::ui::widgets::held_run_band(
        ui,
        &crate::ui::widgets::HeldRunBand {
            numbers: &warning.numbers(),
            message: &warning.message(),
            caution: None,
            run_anyway: "Run anyway",
            run_anyway_hint: "Start the run: it pauses if the drive comes down to the reserve",
            stop: "Stop",
            stop_hint: "Drop the run before it starts",
        },
    );
    match answer {
        Some(crate::ui::widgets::HeldRunAnswer::RunAnyway) => cx
            .wb
            .outbox
            .push(crate::workbench::framework::requests::RunPlanAnyway),
        Some(crate::ui::widgets::HeldRunAnswer::Stop) => cx.execute(ids::STOP_SIMULATION),
        None => {}
    }
}

/// The band of the running run paused because its results drive came down
/// to the reserve, with Resume, which looks at the drive again, and Stop.
/// Nothing while the run writes.
fn pause_band(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(pause) = cx.model.simulation.execution.disk_paused.clone() else {
        return;
    };
    let numbers = pause.message();
    let message = format!(
        "{numbers} Resume looks at the drive again; Stop ends the run, keeping what Keep partial \
         results keeps."
    );
    let answer = crate::ui::widgets::held_run_band(
        ui,
        &crate::ui::widgets::HeldRunBand {
            numbers: &numbers,
            message: &message,
            caution: None,
            run_anyway: "Resume",
            run_anyway_hint: "Look at the drive again, and write on if it has room above the reserve",
            stop: "Stop",
            stop_hint: "Stop the run",
        },
    );
    match answer {
        Some(crate::ui::widgets::HeldRunAnswer::RunAnyway) => {
            cx.model.simulation.execution.resume_disk_pause = true;
        }
        Some(crate::ui::widgets::HeldRunAnswer::Stop) => cx.execute(ids::STOP_SIMULATION),
        None => {}
    }
}

/// What a page's own action does.
type PageAction = fn(&mut Cx<'_, SimulateFeature>);

/// The one thing a page adds or does, where it has one: an analysis, the
/// Options page's Reset to defaults. A source is placed on the schematic, so
/// the other pages have none here; the Variables, Outputs, Corners & sweeps,
/// Models, Stimuli and Connect rules pages have controls of their own.
fn page_action(page: SimulationPage) -> Option<(&'static str, PageAction)> {
    match page {
        SimulationPage::Analyses => Some((SimulateCommand::AddAnalysis.spec().label, |cx| {
            cx.execute(SimulateCommand::AddAnalysis.key());
        })),
        SimulationPage::Solver => Some(("Reset to defaults", page_solver::reset_to_defaults)),
        _ => None,
    }
}

/// The bar every Simulate page opens with: the test's name, the cell it
/// simulates and the configuration it runs it in; the page's own action; then, at
/// the right end, the plot under the Analyses page and the test's newest run,
/// and on a run set page whose mode Run does not use, the mode Run uses and
/// the control that makes it this page's. The Stimuli page reports how many
/// sources the test drives differently from the drawing.
pub(super) fn page_bar(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, page: SimulationPage) {
    let test = cx.model.sim_setup.active_plan_name().as_str().to_owned();
    let root = cx.model.plan_root_reference();
    let design = format!("{} \u{b7} {}", root.cell, root.view);
    let cells = plan_configuration::CellChoices::of(cx.model);
    let choices = plan_configuration::ConfigurationChoices::of(cx.model);
    let prior = prior_plan_run(cx.model);
    let action = page_action(page);
    let plot = (page == SimulationPage::Analyses).then(|| {
        let availability = cx.foreign_availability(ids::SHOW_PLOT);
        let label = if cx.wb.plot_shown() {
            "Hide plot"
        } else {
            "Show plot"
        };
        (label, availability)
    });
    // The Analyses page's Duplicate and Remove act on the list's selection.
    let selection = if page == SimulationPage::Analyses {
        selected_analyses(cx.state)
    } else {
        Vec::new()
    };
    let mut cell = None;
    let mut picked = None;
    let mut acted = false;
    let mut duplicate = false;
    let mut remove = false;
    let mut open_prior = false;
    let mut toggle_split = false;
    let mut variables = None;
    let mut outputs = None;
    let mut run_set = None;
    let mut models = None;
    let mut connect_rules = None;
    let mut excitations = None;
    let note = page_runset::mode_note(page, cx.model.sim_setup.run_set.mode);
    let mut use_mode = false;
    let mut bar = PageBar::new();
    if let Some((report, _)) = &note {
        bar = bar.report(report.clone(), None);
    }
    if page == SimulationPage::Excitations
        && let Some(forms) = page_excitations::report(cx.model)
    {
        bar = bar.fact(forms);
    }
    bar.show_with_end(
        ui,
        |ui| {
            let t = Tokens::get(ui.ctx());
            ui.label(
                RichText::new(&test)
                    .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
                    .color(t.color.text),
            );
            let dim = |text: &str| {
                RichText::new(text)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_dim)
            };
            match &cells {
                Some(cells) => {
                    ui.label(dim("simulates"));
                    cell = cell_select(ui, cells);
                }
                None => {
                    ui.label(dim(&design));
                }
            }
            picked = configuration_select(ui, &choices);
            // Each page's buttons are its own controls, not the ones in that
            // place on the page before: Remove here and the Variables page's
            // Import… would otherwise be one control to egui.
            let own = |ui: &mut Ui, label: &str, unavailable: Option<&str>| {
                ui.push_id(label, |ui| {
                    Button::new(label)
                        .unavailable(unavailable)
                        .show(ui)
                        .clicked()
                })
                .inner
            };
            if let Some((label, _)) = action {
                let spent =
                    page == SimulationPage::Solver && !page_solver::resets_anything(cx.model);
                acted = own(
                    ui,
                    label,
                    spent.then_some("Every option is already at its default."),
                );
            }
            if page == SimulationPage::Analyses {
                let unchosen = selection.is_empty().then_some("Select an analysis first.");
                duplicate = own(ui, "Duplicate", unchosen);
                remove = own(ui, "Remove", unchosen);
            }
            if page == SimulationPage::Variables {
                variables = Some(page_variables::bar(ui, cx));
            }
            if page == SimulationPage::Outputs {
                outputs = Some(page_outputs::bar(ui, cx));
            }
            if page.run_mode().is_some() {
                run_set = Some(page_runset::bar(ui, cx, page));
            }
            if page == SimulationPage::Models {
                models = Some(page_models::bar(ui, cx));
            }
            if page == SimulationPage::ConnectRules {
                connect_rules = Some(page_connect_rules::bar(ui, cx));
            }
            if page == SimulationPage::Excitations {
                excitations = Some(page_excitations::bar(ui, cx));
            }
        },
        |ui| {
            if let Some(prior) = &prior {
                let hover = match &prior.name {
                    Some(name) => format!(
                        "Open this test's newest run, Run {} \u{b7} {name}, in Results",
                        prior.sequence
                    ),
                    None => "Open this test's newest run in Results".to_owned(),
                };
                open_prior = Button::new(&format!("Open Run {}", prior.sequence))
                    .show(ui)
                    .on_hover_text(hover)
                    .clicked();
            }
            if let Some((label, availability)) = &plot {
                toggle_split = split_button(ui, label, availability);
            }
            if let Some((_, switch)) = &note {
                use_mode = Button::new(switch)
                    .show(ui)
                    .on_hover_text("Make Run use this page's setup.")
                    .clicked();
            }
        },
    );
    if use_mode && let Some(mode) = page.run_mode() {
        cx.execute(SimulateCommand::RunMode(mode).key());
    }
    if let Some(cell) = cell
        && let Err(error) = plan_configuration::commit_simulated_cell(cx, cell)
    {
        cx.wb.prompt_warning(format!(
            "The cell the test simulates was not changed: {error}"
        ));
    }
    if let Some(design) = picked
        && let Err(error) = plan_configuration::commit_design_configuration(cx, design)
    {
        cx.wb
            .prompt_warning(format!("The configuration was not changed: {error}"));
    }
    if let Some(presses) = variables {
        page_variables::hold_presses(cx, presses);
    }
    if let Some(presses) = outputs {
        page_outputs::hold_presses(cx, presses);
    }
    if let Some(presses) = run_set {
        page_runset::hold_presses(cx, presses);
    }
    if let Some(presses) = models {
        page_models::hold_presses(cx, presses);
    }
    if let Some(presses) = connect_rules {
        page_connect_rules::hold_presses(cx, presses);
    }
    if let Some(verb) = excitations {
        page_excitations::hold_presses(cx, verb);
    }
    if acted && let Some((_, act)) = action {
        act(cx);
    }
    if duplicate {
        duplicate_analyses(cx, &selection);
    }
    if remove {
        delete_analyses(cx, &selection);
    }
    if open_prior && let Some(PriorPlanRun { index, .. }) = prior {
        // Selecting first is what carries the object: the command owns the
        // workspace half of the destination and nothing else.
        if cx.model.simulation.select_run(index) {
            cx.execute(ids::OPEN_RUN_IN_RESULTS);
        }
    }
    if toggle_split {
        cx.execute(ids::SHOW_PLOT);
    }
}

/// The cell the test simulates: the project's top cell, which it follows
/// until it names another, or one it names. As wide as its longest choice,
/// within what a bar spares one control. Returns the one picked this frame,
/// `None` in it for the project's top cell.
fn cell_select(
    ui: &mut Ui,
    choices: &plan_configuration::CellChoices,
) -> Option<Option<crate::state::CellViewRef>> {
    let width = select_width(ui, &choices.options).min(DESIGN_SELECT_MAX_WIDTH);
    select(
        ui,
        "simulation.plan.cell",
        plan_configuration::CELL_LABEL,
        &choices.selected,
        &choices.options,
        width,
    )
    .and_then(|index| choices.value(index))
}

/// The configuration the test runs its design in: the one the project marks
/// for runs, which it follows until it names another, or one it names. The
/// select is as wide as its longest choice, within what a bar spares one
/// control. Returns the one picked this frame.
fn configuration_select(
    ui: &mut Ui,
    choices: &plan_configuration::ConfigurationChoices,
) -> Option<DesignConfiguration> {
    let width = select_width(ui, &choices.options).min(DESIGN_SELECT_MAX_WIDTH);
    select(
        ui,
        "simulation.plan.configuration",
        plan_configuration::CONFIGURATION_LABEL,
        &choices.selected,
        &choices.options,
        width,
    )
    .and_then(|index| choices.value(index))
}

/// The most of the bar the cell's select and the configuration's each take.
const DESIGN_SELECT_MAX_WIDTH: f32 = 300.0;

/// Show the retained result's plot in the dock under this page, rather than
/// leaving the page for it.
fn split_button(
    ui: &mut Ui,
    label: &str,
    availability: &crate::workbench::framework::command_registry::CommandAvailability,
) -> bool {
    use crate::workbench::framework::command_registry::CommandAvailability;
    let unavailable = match availability {
        CommandAvailability::Disabled(reason) => Some(*reason),
        _ => None,
    };
    Button::new(label)
        .enabled(availability.is_available())
        .unavailable(unavailable)
        .show(ui)
        .on_hover_text("Show the newest run's plot in the dock under this page")
        .clicked()
}
