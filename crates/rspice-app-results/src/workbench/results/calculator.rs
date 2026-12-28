//! The waveform calculator, a page of the Results dock.
//!
//! A calculator over simulation results is something you keep open *while*
//! reading the plot: you place a cursor, read a value, refine the
//! expression. It stands in the dock under the strips, so it never covers
//! the curves it reads and plots into, beside the Measurements and Cursors
//! pages its Keep and Add to outputs feed.

mod composer;
mod panel;

use egui::Ui;

use crate::ui::tokens::Tokens;
use crate::workbench::app_state::session::calculator::CalculatorPanel;
use crate::workbench::documents::result_document::ResultsParts;
use crate::workbench::framework::requests::AddToOutputs;

/// A column `size` big whose parts stand top to bottom.
fn column(ui: &mut Ui, size: egui::Vec2, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(size);
        add(ui);
    });
}

/// A hairline down between two panes, `height` tall.
fn separator(ui: &mut Ui, height: f32, t: &Tokens) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(1.0, height), egui::Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range(),
        egui::Stroke::new(1.0, t.color.border),
    );
}

/// The calculator as the Results dock's page: the expression and the verbs
/// on the page's bar, then the catalogue, the open form or the history, and
/// the value per member, side by side the page's height.
pub fn dock_page(ui: &mut Ui, panel: &mut CalculatorPanel, state: &mut ResultsParts<'_>) {
    use rspice_app_workbench::workbench::docks::console;
    let t = Tokens::get(ui.ctx());
    let cursors = state.results.session.cursors;
    // Results read to the reader's digits, as every other readout does.
    panel.digits = Some(usize::from(
        state
            .results_reads()
            .presentation_policy()
            .displayed_significant_digits()
            .get(),
    ));
    // The test an expression is added to as an output.
    let test = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .is_ok()
        .then(|| state.model.sim_setup.active_plan_name().as_str().to_owned());
    let plot_refusal = crate::workbench::documents::result_document::expression_plot_refusal(
        state.results_reads(),
    );
    let mut asks = composer::Asks::default();
    console::toolbar(ui, |ui| {
        ui.horizontal(|ui| {
            let simulation = &state.model.simulation;
            // The line takes the bar up to the verbs, less one gap.
            let verbs = CalculatorPanel::verbs_width(ui) + 8.0;
            let width = (ui.available_width() - verbs).max(320.0);
            panel.expression_line(ui, width, simulation, cursors);
            asks = panel.verbs(ui, simulation, cursors, test.as_deref(), plot_refusal);
        });
    });
    if asks.plot {
        plot_expression(panel, state);
    }
    if asks.add_to_outputs {
        let expression = panel.expression.trim().to_owned();
        state.workbench.outbox.push(AddToOutputs(expression));
    }
    let simulation = &state.model.simulation;
    let height = ui.available_height();
    let page = ui.available_width();
    let catalogue = (page * 0.28).clamp(260.0, 400.0);
    let form = (page * 0.36).clamp(340.0, 520.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        column(ui, egui::vec2(catalogue, height), |ui| {
            ui.add_space(8.0);
            panel.catalogue(ui, height - 44.0);
        });
        separator(ui, height, &t);
        column(ui, egui::vec2(form, height), |ui| {
            ui.add_space(8.0);
            if !panel.form(ui, simulation) {
                panel.signals(ui, simulation);
            }
        });
        separator(ui, height, &t);
        ui.vertical(|ui| {
            ui.set_min_height(height);
            ui.add_space(8.0);
            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(10, 0))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(panel.against(simulation, cursors))
                                .color(t.color.text_dim),
                        )
                        .wrap(),
                    );
                });
            ui.add_space(6.0);
            if !panel.member_table(ui, simulation, cursors) {
                panel.history_list(ui, height - 48.0);
            }
        });
    });
}

/// Hand the expression to the waves strips as an expression trace on the
/// active analysis and show it.
///
/// The tool stays open: plotting is a step in composing an expression, not
/// the end of the task.
pub fn plot_expression(panel: &mut CalculatorPanel, state: &mut ResultsParts<'_>) {
    let expression = panel.expression.trim().to_owned();
    if expression.is_empty() {
        return;
    }
    let Some(analysis_index) = state.model.simulation.view.active_analysis_idx else {
        state
            .workbench
            .prompt_warning("Pick an analysis in the data browser to plot an expression.");
        return;
    };
    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    let Some(analysis) = run.analyses.get(analysis_index) else {
        return;
    };
    let analysis_key = crate::workbench::documents::result_document::AnalysisPresentationKey::new(
        run.dataset_id,
        analysis,
    );
    let cursors = state.results.session.cursors;
    panel.evaluate(&state.model.simulation, cursors);
    let refused = panel
        .evaluation(&state.model.simulation, cursors)
        .and_then(|found| found.outcome.as_ref().err());
    if let Some(error) = refused {
        let error = format!("Expression was not plotted: {error}");
        state.workbench.prompt_warning(error);
        return;
    }
    let added = crate::workbench::documents::result_document::keep_plotted_expression(
        state,
        analysis_key,
        expression.clone(),
    );
    let added = match added {
        Ok(added) => added,
        Err(error) => {
            state.report_failure_with_cause(
                "Expression not plotted",
                "Results could not plot the expression in the view, so the view is as it was.",
                &error,
            );
            return;
        }
    };
    let (results, wb) = (&mut *state.results, &mut *state.workbench);
    results.session.viewer = crate::workbench::documents::result_document::ResultViewer::Waves;
    wb.activate(crate::workbench::state::Workspace::Results);
    // The strips are in front of the reader now; the status bar confirms it.
    wb.prompt(if added {
        format!("Plotted {expression}")
    } else {
        format!("{expression} is already plotted")
    });
}
