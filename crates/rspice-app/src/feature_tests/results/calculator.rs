//! The waveform calculator's Plot through a whole application.

use rspice_app_results::workbench::results::calculator::*;

/// Press the calculator's Plot.
fn plot(state: &mut crate::workbench::app_state::AppState) {
    let mut panel = std::mem::take(&mut state.results.calculator_panel);
    plot_expression(&mut panel, &mut state.results_parts());
    state.results.calculator_panel = panel;
}

#[test]
fn plotting_keeps_the_tool_open_and_never_duplicates_a_trace() {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    let analysis = rspice_app_state::state::AnalysisResult::new(
        1,
        rspice_app_state::state::AnalysisType::Transient,
        "TRAN",
    )
    .with_waveforms(vec![
        rspice_app_state::state::RetainedTrace::new(
            "V(out)",
            vec![0.0, 1.0],
            vec![1.0, 2.0],
            "#00aaff",
        ),
        rspice_app_state::state::RetainedTrace::new(
            "V(in)",
            vec![0.0, 1.0],
            vec![1.0, 1.0],
            "#ffaa00",
        ),
    ]);
    let mut run = rspice_app_state::state::SimulationRun::new(1);
    run.add_analysis(analysis);
    app.state.model.simulation.retained.runs = vec![run].into();
    assert!(app.state.model.simulation.select_run(0));
    app.state.workbench.show_calculator_page();
    app.state.results.calculator_panel.expression = "V(out)/V(in)".to_owned();

    plot(&mut app.state);
    assert_eq!(app.state.prompt_text(), Some("Plotted V(out)/V(in)"));
    plot(&mut app.state);
    app.state.drain_notices(&egui::Context::default());
    // The reader is looking at the strips: the answer is the status
    // bar's, and nothing is interrupted for it.
    assert_eq!(
        app.state.prompt_text(),
        Some("V(out)/V(in) is already plotted")
    );
    assert!(app.state.workbench.toasts.activity().is_empty());

    let traces = app
        .state
        .results
        .results
        .session
        .exprs
        .get(&0)
        .expect("trace recorded");
    assert_eq!(traces.len(), 1, "the same expression plotted twice");
    assert_eq!(traces[0].text, "V(out)/V(in)");
    assert!(
        app.state
            .model
            .workspace
            .content
            .visualization_documents_dirty
    );
    assert!(
        app.state.workbench.dock_shows(
            rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Calculator
        ),
        "plotting leaves the calculator in front"
    );
}

#[test]
fn an_empty_expression_plots_nothing() {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.results.calculator_panel.expression = "   ".to_owned();

    plot(&mut app.state);

    assert!(app.state.results.results.session.exprs.is_empty());
}
