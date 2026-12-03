//! Outputs added from outside the Outputs page: Results' Add measurement,
//! the dock's measurement form, the calculator and a trace's menu. Each
//! writes to the open test through the real store, as one step of Undo,
//! names the test in the status bar, and selects the output that already
//! reads an expression rather than adding it twice.

use egui::accesskit::Role;
use rspice_app_workbench::workbench::state::Workspace;
use rspice_app_workbench::workbench::state::workbench_session::ConsolePage;

use super::saved_outputs::{add_output, one_pole_amplifier};
use crate::feature_tests::engineer::{Engineer, output_value};

/// The amplifier's phase margin, as a catalogue call.
const PHASE_MARGIN: &str = "phaseMargin(V(out)/V(in))";
/// What an output reading it is named: the function it calls.
const MARGIN_NAME: &str = "phaseMargin";

/// The single pole's margin with a 1 kΩ load: `a0 = 10`, so
/// `180° - atan(sqrt(99))`.
fn margin_at_one_kilohm() -> f64 {
    180.0 - 99.0_f64.sqrt().atan().to_degrees()
}

/// The open test's outputs, each its name and its expression.
fn outputs(e: &Engineer) -> Vec<(String, String)> {
    let model = &e.replay.app.state.model;
    let plan = model
        .sim_setup
        .stable_analysis_plan()
        .expect("a new project has a test")
        .id();
    model
        .workspace
        .content
        .plan_data(plan)
        .map(|payload| {
            payload
                .saved_outputs
                .iter()
                .map(|output| (output.name.clone(), output.source_expression.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The open test's name.
fn test_name(e: &Engineer) -> String {
    e.replay
        .app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned()
}

/// What the status bar says, without the mark a repeated answer carries.
fn status(e: &Engineer) -> String {
    e.replay
        .app
        .state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.trim_end_matches('\u{a0}').to_owned())
        .unwrap_or_default()
}

/// One step of Undo leaves the test's outputs as `before`.
fn undo_once_restores(e: &mut Engineer, before: &[(String, String)]) {
    assert!(
        matches!(
            e.replay.app.state.model.undo_simulation_setup(),
            Some(Ok(_))
        ),
        "the change is a step of Undo"
    );
    assert_eq!(outputs(e), before, "one step of Undo takes it back");
}

/// A phase margin added over a run is an output of the test that made the
/// run, read on that run at once: the single pole's 95.74°. No view keeps
/// it, the status bar names the test and says what it reads, since over
/// the Plot page nothing else does, and one step of Undo takes it back.
#[test]
fn a_measurement_added_over_a_run_is_an_output_of_its_test_read_on_the_run() {
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    e.run();
    let before = outputs(e);

    let margin = e.measure(PHASE_MARGIN);

    let expected = margin_at_one_kilohm();
    assert!(
        (margin - expected).abs() < 0.05,
        "the run reads {margin}°, not the single pole's {expected}°"
    );
    let mut added = before.clone();
    added.push((MARGIN_NAME.to_owned(), PHASE_MARGIN.to_owned()));
    assert_eq!(outputs(e), added, "the test gains the measurement");
    assert!(
        e.replay
            .app
            .state
            .model
            .workspace
            .content
            .visualization_documents
            .iter()
            .all(|document| document.measurements().is_empty()),
        "no view keeps it"
    );
    assert_eq!(
        status(e),
        format!(
            "Added {MARGIN_NAME} to the outputs of {}. It reads {margin:.2}\u{b0} on Run 1.",
            test_name(e)
        )
    );
    // Results lists it where it listed a measurement, under the test.
    let workbench = &mut e.replay.app.state.workbench;
    workbench.activate(Workspace::Results);
    workbench.open_console();
    workbench.choose_dock_page(ConsolePage::Measurements, false);
    e.step(Vec::new());
    let painted = e.painted();
    assert!(
        painted.contains(&format!("Outputs of {}", test_name(e)))
            && painted.contains(&format!("{margin:.2}")),
        "the Measurements page lists the output with its value: {painted}"
    );
    undo_once_restores(e, &before);
}

/// An output added on the Outputs page after a run reads its value there
/// from that run's data, with no new run: the single pole's 95.74°, where
/// the row read a dash. One the run's data cannot answer, a current the run
/// did not save, keeps the dash and says why.
#[test]
fn an_output_added_after_a_run_reads_its_value_on_the_outputs_page() {
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    e.run();
    let runs = e.replay.app.state.model.simulation.retained.runs.len();

    add_output(e, MARGIN_NAME, PHASE_MARGIN, true);
    add_output(e, "load", "max(I(rload))", true);
    let rows = e
        .step(Vec::new())
        .iter()
        .filter(|control| control.role == Role::Row)
        .map(|control| control.label.clone())
        .collect::<Vec<_>>();
    let row = |name: &str| {
        rows.iter()
            .find(|label| label.starts_with(&format!("Name: {name},")))
            .cloned()
            .unwrap_or_else(|| panic!("the {name} row: {rows:?}"))
    };
    let margin = row(MARGIN_NAME);
    let expected = format!("Value: {:.2}", margin_at_one_kilohm());
    assert!(margin.contains(&expected), "{expected} in {margin}");
    let load = row("load");
    assert!(load.contains("Value: \u{2014}"), "{load}");
    assert!(
        load.contains("Status: The run saved no signal named I(rload)"),
        "the row says why in plain words: {load}"
    );
    assert_eq!(
        e.replay.app.state.model.simulation.retained.runs.len(),
        runs,
        "no run was started"
    );
}

/// Whether Results, in front, says the shown run is out of date.
fn results_say_out_of_date(e: &mut Engineer) -> bool {
    e.replay.app.state.workbench.activate(Workspace::Results);
    e.step(Vec::new());
    e.step(Vec::new());
    e.painted().contains("Out of date")
}

/// Outputs are read after a run, so a measurement added over it, or taken
/// back, leaves the run current; turning the Save tick of an output the run
/// held makes it out of date, since a rerun would keep other signals.
#[test]
fn an_added_output_leaves_its_run_current_and_a_save_tick_does_not() {
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    e.run();
    let before = outputs(e);

    e.measure(PHASE_MARGIN);
    assert!(!results_say_out_of_date(e), "adding an output");
    undo_once_restores(e, &before);
    assert!(!results_say_out_of_date(e), "taking it back");
    e.measure(PHASE_MARGIN);
    // Run again, so the run holds the output whose tick turns.
    e.run();
    assert!(!results_say_out_of_date(e), "a run that holds the output");

    e.setup_page("Outputs");
    // Its row's Save tick, the table's only one: the test has no other
    // output. No row is selected, so the tick turns this row alone.
    e.replay.app.state.simulate.selected_saved_output = None;
    assert_eq!(outputs(e).len(), 1, "{:?}", outputs(e));
    e.press("Save", Role::CheckBox);
    e.step(Vec::new());
    assert!(
        results_say_out_of_date(e),
        "turning its Save tick: {}",
        e.painted()
    );
}

/// The dock's Add measurement over Results, before any run, adds to the
/// open test and stays on Results; Simulate's Outputs page has the row
/// selected.
#[test]
fn the_docks_add_measurement_adds_to_the_open_test_with_no_run() {
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    let before = outputs(e);
    let workbench = &mut e.replay.app.state.workbench;
    workbench.activate(Workspace::Results);
    workbench.open_console();
    workbench.choose_dock_page(ConsolePage::Measurements, false);

    e.press("+ Add measurement\u{2026}", Role::Button);
    e.press("Expression", Role::TextInput);
    e.type_text(PHASE_MARGIN);
    e.press("Add to outputs", Role::Button);
    e.step(Vec::new());

    let app = &e.replay.app;
    assert!(app.state.model.simulation.retained.runs.is_empty());
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert!(app.state.results.result_document_dialog.is_none());
    let mut added = before.clone();
    added.push((MARGIN_NAME.to_owned(), PHASE_MARGIN.to_owned()));
    assert_eq!(outputs(e), added);
    assert_eq!(
        e.replay.app.state.simulate.selected_saved_output.as_deref(),
        Some(MARGIN_NAME)
    );
    let test = test_name(e);
    assert_eq!(
        status(e),
        format!(
            "Added {MARGIN_NAME} to the outputs of {test}. It is read on the next run of {test}."
        )
    );
    undo_once_restores(e, &before);

    // The next run reads it.
    e.press("+ Add measurement\u{2026}", Role::Button);
    e.press("Expression", Role::TextInput);
    e.type_text(PHASE_MARGIN);
    e.press("Add to outputs", Role::Button);
    e.run();
    let margin = output_value(&e.replay.app, PHASE_MARGIN)
        .expect("the output")
        .expect("a value");
    assert!((margin - margin_at_one_kilohm()).abs() < 0.05, "{margin}");
}

/// The calculator's Add to outputs adds its expression to the open test,
/// read on the shown run at once; added again, it selects the output and
/// adds nothing.
#[test]
fn the_calculator_adds_its_expression_and_a_second_add_selects_it() {
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    e.run();
    let before = outputs(e);
    // The calculator opens on its page of the Results dock, as E opens it.
    e.replay.app.state.workbench.show_calculator_page();
    e.replay.app.state.results.calculator_panel.expression = PHASE_MARGIN.to_owned();

    e.press("Add to outputs", Role::Button);
    e.step(Vec::new());

    let mut added = before.clone();
    added.push((MARGIN_NAME.to_owned(), PHASE_MARGIN.to_owned()));
    assert_eq!(outputs(e), added);
    let margin = output_value(&e.replay.app, PHASE_MARGIN)
        .expect("the output")
        .expect("a value read on the shown run");
    assert!((margin - margin_at_one_kilohm()).abs() < 0.05, "{margin}");

    // Spelled otherwise, it is the same expression.
    e.replay.app.state.results.calculator_panel.expression =
        "phasemargin( v(out) / v(in) )".to_owned();
    e.replay.app.state.simulate.selected_saved_output = None;
    e.press("Add to outputs", Role::Button);
    e.step(Vec::new());
    assert_eq!(outputs(e), added, "nothing is added twice");
    assert_eq!(
        e.replay.app.state.simulate.selected_saved_output.as_deref(),
        Some(MARGIN_NAME),
        "the output that reads it is selected"
    );
    assert_eq!(
        status(e),
        format!(
            "phasemargin( v(out) / v(in) ) is already an output of {}.",
            test_name(e)
        )
    );
    undo_once_restores(e, &before);
}

/// A trace's Add to outputs adds the signal to the test that made its run.
#[test]
fn a_traces_menu_adds_its_signal_to_the_test() {
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    e.run();
    let before = outputs(e);
    assert!(
        before.iter().all(|(_, expression)| expression != "V(out)"),
        "the test does not read V(out) yet"
    );

    e.context_menu("V(out)");
    e.press("Add to outputs", Role::Button);
    e.step(Vec::new());

    let mut added = before.clone();
    added.push(("V(out)".to_owned(), "V(out)".to_owned()));
    assert_eq!(outputs(e), added);
    assert_eq!(
        status(e),
        format!("Added V(out) to the outputs of {}.", test_name(e))
    );
    undo_once_restores(e, &before);
}

/// An output's expression edited after a run is read again on the run,
/// which stays current: its value is the new expression's, not the one the
/// run kept.
#[test]
fn an_output_edited_after_a_run_is_read_again_on_it() {
    const BANDWIDTH: &str = "bandwidth(V(out)/V(in))";
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    let workbench = &mut e.replay.app.state.workbench;
    workbench.activate(Workspace::Results);
    workbench.open_console();
    workbench.choose_dock_page(ConsolePage::Measurements, false);
    e.press("+ Add measurement\u{2026}", Role::Button);
    e.press("Expression", Role::TextInput);
    e.type_text(BANDWIDTH);
    e.press("Add to outputs", Role::Button);
    e.run();
    let kept = output_value(&e.replay.app, BANDWIDTH)
        .expect("the output")
        .expect("a value the run kept");

    // The expression edited as the Outputs page commits it.
    let model = &mut e.replay.app.state.model;
    let plan = model.sim_setup.stable_analysis_plan().expect("a test").id();
    let before = model.workspace.content.plan_data(plan).cloned();
    let mut edited = before
        .as_ref()
        .and_then(|payload| {
            payload
                .saved_outputs
                .iter()
                .find(|output| output.source_expression == BANDWIDTH)
        })
        .cloned()
        .expect("the output");
    let id = edited.id;
    edited.source_expression = PHASE_MARGIN.to_owned();
    model
        .workspace
        .content
        .replace_saved_output(plan, id, edited)
        .expect("the edit");
    model
        .sim_setup
        .commit_active_plan_payload_change(
            "Edited output bandwidth.",
            before.as_ref(),
            model.workspace.content.plan_data(plan),
        )
        .expect("the commit");
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);

    let margin = output_value(&e.replay.app, PHASE_MARGIN)
        .expect("the output")
        .expect("a value read again");
    assert!(
        (margin - margin_at_one_kilohm()).abs() < 0.05,
        "{margin}, not the {kept} the run kept"
    );
    assert!(!results_say_out_of_date(e));
}
