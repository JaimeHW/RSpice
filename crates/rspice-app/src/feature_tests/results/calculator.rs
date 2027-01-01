//! The waveform calculator's Plot through a whole application.

use rspice_app_results::workbench::results::calculator::*;

/// Press the calculator's Plot.
fn plot(state: &mut crate::workbench::app_state::AppState) {
    let mut panel = std::mem::take(&mut state.results.calculator_panel);
    plot_expression(&mut panel, &mut state.results_parts(), PlotInto::Pane);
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
    assert!(app.state.workbench.toasts.queued().is_empty());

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

/// What the calculator keeps stands on the data browser's Expressions tab:
/// a press puts it back in the field, and its menu takes it away. What was
/// evaluated is offered again at the end of the field.
#[test]
fn kept_expressions_stand_on_the_expressions_tab_and_recent_ones_in_the_field() {
    use crate::feature_tests::replay::{Replay, only};
    use egui::accesskit::Role;

    let mut replay = Replay::new();
    let analysis = rspice_app_state::state::AnalysisResult::new(
        1,
        rspice_app_state::state::AnalysisType::Transient,
        "TRAN",
    )
    .with_waveforms(vec![rspice_app_state::state::RetainedTrace::new(
        "V(out)",
        vec![0.0, 1.0],
        vec![1.0, 3.0],
        "#00aaff",
    )]);
    let mut run = rspice_app_state::state::SimulationRun::new(1);
    run.add_analysis(analysis);
    replay.app.state.model.simulation.retained.runs = vec![run].into();
    assert!(replay.app.state.model.simulation.select_run(0));
    replay.app.state.workbench.show_calculator_page();
    let held = |replay: &Replay| replay.app.state.results.calculator_panel.expression.clone();
    let hold = |replay: &mut Replay, text: &str| {
        replay.app.state.results.calculator_panel.expression = text.to_owned();
        replay.frames(Vec::new());
    };

    hold(&mut replay, "max(V(out))");
    replay.click("Keep", Role::Button);
    hold(&mut replay, "min(V(out))");
    replay.click("Evaluate", Role::Button);
    replay.click("Clear", Role::Button);
    assert_eq!(held(&replay), "");

    replay.click("Recent expressions", Role::Button);
    replay.click("min(V(out))", Role::Button);
    assert_eq!(held(&replay), "min(V(out))");

    let kept_row = |replay: &mut Replay| {
        let controls = replay.frames(Vec::new());
        controls
            .iter()
            .find(|control| control.role == Role::Row && control.label.contains("max(V(out))"))
            .map(|row| row.center)
    };
    replay.click("Expressions, 1", Role::Button);
    let row = kept_row(&mut replay).expect("the kept expression is listed");
    replay.press_at(row);
    assert_eq!(held(&replay), "max(V(out))");

    // The press put the keyboard in the calculator's field. F2 opens the
    // name of the row it selected all the same, and again once it is renamed.
    for name in ["peak", "highest"] {
        replay.key(egui::Key::F2, egui::Modifiers::NONE);
        replay.type_text(name);
        replay.key(egui::Key::Enter, egui::Modifiers::NONE);
        replay.frames(Vec::new());
        let kept = &replay.app.state.results.results.kept_expressions;
        assert_eq!(kept[0].name, name);
    }
    assert_eq!(held(&replay), "max(V(out))", "nothing was typed there");

    let row = kept_row(&mut replay).expect("it stays listed");
    replay.press_with(row, egui::PointerButton::Secondary, egui::Modifiers::NONE);
    replay.click("Remove", Role::Button);
    let controls = replay.frames(Vec::new());
    only(&controls, "Expressions, 0", Role::Button);
    assert_eq!(kept_row(&mut replay), None);
    assert_eq!(
        held(&replay),
        "max(V(out))",
        "the field keeps what it holds"
    );
}

/// A signal clicked in the list goes in where the caret stands and leaves it
/// after itself, with the keyboard on the field, so an expression is built by
/// clicking and typing in turn. A measurement's form writes its call there
/// too, and edits the call only when the field holds that call alone.
#[test]
fn signals_and_functions_go_in_where_the_caret_stands() {
    use crate::feature_tests::replay::{PRIMARY, Replay, only};
    use egui::Key;
    use egui::accesskit::Role;

    let mut replay = Replay::new();
    let analysis = rspice_app_state::state::AnalysisResult::new(
        1,
        rspice_app_state::state::AnalysisType::Transient,
        "TRAN",
    )
    .with_waveforms(
        ["V(out)", "V(in)"]
            .map(|name| {
                rspice_app_state::state::RetainedTrace::new(
                    name,
                    vec![0.0, 1.0],
                    vec![1.0, 1.0],
                    "#00aaff",
                )
            })
            .into(),
    );
    let mut run = rspice_app_state::state::SimulationRun::new(1);
    run.add_analysis(analysis);
    replay.app.state.model.simulation.retained.runs = vec![run].into();
    assert!(replay.app.state.model.simulation.select_run(0));
    replay.app.state.workbench.show_calculator_page();
    let held = |replay: &Replay| replay.app.state.results.calculator_panel.expression.clone();

    replay.click("Insert signal V(out), unit V", Role::Button);
    replay.type_text("-");
    replay.click("Insert signal V(in), unit V", Role::Button);
    replay.type_text("*2");
    assert_eq!(held(&replay), "V(out)-V(in)*2");

    let open_form = |replay: &mut Replay| {
        let controls = replay.frames(Vec::new());
        let row = controls
            .iter()
            .find(|control| control.role == Role::Button && control.label.starts_with("rms("))
            .expect("the catalogue lists rms");
        replay.press_at(row.center);
    };
    replay.key(Key::A, PRIMARY);
    replay.type_text("rms(V(out))");
    open_form(&mut replay);
    replay.click("Insert", Role::Button);
    assert_eq!(held(&replay), "rms(V(out))", "the call it was, edited");

    open_form(&mut replay);
    let controls = replay.frames(Vec::new());
    let field = controls
        .iter()
        .find(|control| control.role == Role::TextInput && control.value == "rms(V(out))")
        .expect("the expression field");
    replay.press_at(field.center);
    replay.key(Key::A, PRIMARY);
    replay.type_text("1.2*");
    let controls = replay.frames(Vec::new());
    replay.press_at(only(&controls, "Insert", Role::Button).center);
    replay.type_text("+1");
    assert_eq!(held(&replay), "1.2*rms(V(out))+1");
}
