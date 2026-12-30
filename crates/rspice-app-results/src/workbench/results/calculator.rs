//! The waveform calculator, a page of the Results dock.
//!
//! A calculator over simulation results is something you keep open *while*
//! reading the plot: you place a cursor, read a value, refine the
//! expression. It stands in the dock under the strips, so it never covers
//! the curves it reads and plots into. What it keeps stands on the data
//! browser's Expressions tab.

mod composer;
mod panel;

use egui::Ui;

use crate::state::SimulationState;
use crate::ui::tokens::Tokens;
pub use crate::workbench::app_state::session::calculator::PlotInto;
use crate::workbench::app_state::session::calculator::{CalculatorPanel, unreadable};
use crate::workbench::documents::result_document::document_edit::measurement::send_to_outputs;
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, ResultsParts, StripChoice, waves,
};
use rspice_results_ui::session::ResultViewerState;
use rspice_results_ui::waves::StripModel;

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
/// on the page's bar, then the catalogue beside the signals or the open form,
/// over the page's width and height. An expression with a value on every
/// member of a family has them listed at the page's end.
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
    panel.read_kept(&state.results.kept_expressions);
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
    // An evaluation that ended away from the frame is shown on this one; one
    // under way is looked at again shortly.
    if panel.settle(&state.model.simulation, cursors) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(30));
    }
    let mut asks = composer::Asks::default();
    let complex_display = state
        .results_reads()
        .presentation_policy()
        .complex_number_display();
    console::toolbar(ui, |ui| {
        ui.horizontal(|ui| {
            let simulation = &state.model.simulation;
            // The line takes the bar up to the verbs, less one gap.
            let verbs = CalculatorPanel::verbs_width(ui) + 8.0;
            let width = (ui.available_width() - verbs).max(320.0);
            panel.expression_line(ui, width, simulation, cursors);
            asks = panel.verbs(
                ui,
                simulation,
                cursors,
                test.as_deref(),
                plot_refusal,
                state
                    .results
                    .keeps_expression(&panel.written_out(simulation)),
                |text| {
                    let models =
                        waves::cached_models(simulation, state.results, complex_display, &t);
                    active_pane_refuses(simulation, &models, &state.results.session, text)
                },
            );
        });
    });
    if let Some(into) = asks.plot {
        plot_expression(panel, state, into);
    }
    if asks.add_to_outputs {
        send_to_outputs(state, &panel.written_out(&state.model.simulation));
    }
    if asks.keep {
        let written = panel.written_out(&state.model.simulation);
        state.results.keep_expression(&written);
    }
    let simulation = &state.model.simulation;
    if let Some(words) = panel.read_otherwise(simulation, cursors) {
        console::padded(ui, |ui| {
            ui.add_space(4.0);
            ui.add(egui::Label::new(egui::RichText::new(words).color(t.color.text_dim)).truncate());
        });
    }
    let height = ui.available_height();
    let page = ui.available_width();
    // The values are listed only while there are some; the lists have their
    // room otherwise.
    let listed = panel.has_members(simulation, cursors);
    let (catalogue, form) = if listed {
        (
            (page * 0.28).clamp(260.0, 400.0),
            (page * 0.36).clamp(340.0, 520.0),
        )
    } else {
        let catalogue = (page * 0.5).floor();
        (catalogue, page - catalogue - 1.0)
    };
    let mut picked = None;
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
                picked = panel.signals(ui, simulation);
            }
        });
        if listed {
            separator(ui, height, &t);
            ui.vertical(|ui| {
                ui.set_min_height(height);
                ui.add_space(8.0);
                panel.member_table(ui, simulation, cursors);
            });
        }
    });
    if let Some((run, analysis)) = state.model.simulation.active_run_index().zip(picked) {
        crate::workbench::docks::navigator::results_actions::select_result_analysis(
            state, run, analysis,
        );
    }
}

/// Why the active pane, among the strips `models` the sheet draws, cannot
/// take the curve of `text` over the analysis shown, if it cannot.
fn active_pane_refuses(
    simulation: &SimulationState,
    models: &[StripModel],
    session: &ResultViewerState,
    text: &str,
) -> Option<String> {
    use rspice_results_ui::waves::stack::{StripSurface, active_pane};
    let shown = simulation
        .active_run()
        .zip(simulation.active_analysis())
        .map(|(run, analysis)| AnalysisPresentationKey::new(run.dataset_id, analysis));
    let Some((model, pane, _)) = active_pane(models, session, StripSurface::Sheet)
        .filter(|(model, ..)| Some(model.analysis_key) == shown)
    else {
        return Some("No pane of this analysis is active. Click one on the plot first.".to_owned());
    };
    let unit = waves::expression_unit(text, simulation.active_analysis()?, &model.x_unit).ok()?;
    rspice_results_ui::waves::strip_layout::refuses_unit(model, pane, &unit)
}

/// Hand the expression to the waves strips as an expression trace on the
/// active analysis, on the strip `into` names, and show it. The strip
/// evaluates it, away from the frame when it reads stored samples.
///
/// The tool stays open: plotting is a step in composing an expression, not
/// the end of the task.
pub fn plot_expression(panel: &mut CalculatorPanel, state: &mut ResultsParts<'_>, into: PlotInto) {
    let expression = panel.written_out(&state.model.simulation);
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
    if let Some(error) = unreadable(&state.model.simulation, &expression) {
        let error = format!("Expression was not plotted: {error}");
        state.workbench.prompt_warning(error);
        return;
    }
    let onto = match into {
        PlotInto::Pane => None,
        PlotInto::NewStrip => Some(StripChoice::Own),
        PlotInto::ActivePane => state
            .results
            .session
            .active_wave_pane
            .as_ref()
            .filter(|pane| pane.analysis == analysis_key)
            .map(|pane| StripChoice::Pane(pane.unit.clone())),
    };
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
    panel.recall(panel.expression.trim().to_owned());
    // One plotted already is moved to where it is asked for now.
    state
        .results
        .place_expression(analysis_key, &expression, onto);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AnalysisResult, AnalysisType, RetainedTrace, SimulationRun};
    use crate::ui::tokens::Tokens;
    use crate::workbench::documents::result_document::ResultsTestHost;
    use rspice_results::result_presentation::WavePanePresentationKey;

    /// The strips the host's sheet draws, each by its curves: a signal by its
    /// name, an expression by its text.
    fn strips(host: &mut ResultsTestHost) -> Vec<Vec<String>> {
        let models = waves::cached_models(
            &host.model.simulation,
            &mut host.results.results,
            Default::default(),
            &Tokens::default(),
        );
        let model = &models[0];
        let named = |slot: usize| {
            let held = model
                .expression_panes
                .iter()
                .find(|expression| expression.slot == slot);
            held.expect("a drawn expression").text.clone()
        };
        model
            .unit_panes()
            .iter()
            .map(|pane| {
                let axes = std::iter::once((&pane.traces[..], &pane.expressions)).chain(
                    pane.secondary
                        .iter()
                        .map(|axis| (&axis.traces[..], &axis.expressions)),
                );
                axes.flat_map(|(traces, expressions)| {
                    traces
                        .iter()
                        .map(|&trace| model.traces[trace].source_waveform_name.clone())
                        .chain(expressions.iter().map(|&slot| named(slot)))
                        .collect::<Vec<_>>()
                })
                .collect()
            })
            .collect()
    }

    /// Plot puts the curve where its menu says: on the strip of its unit, on
    /// the strip that is active, or on a new one.
    #[test]
    fn a_plotted_expression_goes_where_the_menu_said() {
        let trace = |name: &str, unit: &str| {
            RetainedTrace::new(name, vec![0.0, 1.0], vec![0.0, 1.0], "#fff").with_unit(unit)
        };
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
                .with_waveforms(vec![trace("V(a)", "V"), trace("I(b)", "A")]),
        );
        let analysis = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
        let mut host = ResultsTestHost::default();
        host.model.simulation.retained.runs = vec![run].into();
        assert!(host.model.simulation.select_run(0));
        host.quick_frame();
        assert_eq!(strips(&mut host), [["V(a)"], ["I(b)"]]);
        host.results.results.session.active_wave_pane = Some(WavePanePresentationKey {
            analysis,
            unit: "A".to_owned(),
        });
        for (text, into) in [
            ("V(a)*2", PlotInto::Pane),
            ("V(a)*3", PlotInto::ActivePane),
            ("V(a)*4", PlotInto::NewStrip),
        ] {
            let mut panel = CalculatorPanel::new();
            panel.expression = text.to_owned();
            plot_expression(&mut panel, &mut host.results_parts(), into);
            let _ = strips(&mut host);
        }
        assert_eq!(
            strips(&mut host),
            [
                vec!["V(a)", "V(a)*2"],
                vec!["V(a)*4"],
                vec!["I(b)", "V(a)*3"],
            ]
        );
    }

    /// A signal the analysis does not hold is refused before anything is
    /// plotted.
    #[test]
    fn an_expression_over_a_signal_the_analysis_does_not_hold_is_not_plotted() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("V(a)", vec![0.0, 1.0], vec![0.0, 1.0], "#fff"),
            ]),
        );
        let mut host = ResultsTestHost::default();
        host.model.simulation.retained.runs = vec![run].into();
        assert!(host.model.simulation.select_run(0));
        let mut panel = CalculatorPanel::new();
        panel.expression = "V(a)-V(gone)".to_owned();
        plot_expression(&mut panel, &mut host.results_parts(), PlotInto::Pane);
        assert!(host.results.results.session.exprs.is_empty());
        assert_eq!(
            host.prompt_text(),
            Some("Expression was not plotted: V(gone) is not a signal of TRAN.")
        );
    }
}
