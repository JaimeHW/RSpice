//! A Verilog-A module's instance through the whole application: a module
//! compiled, placed, wired and run, probed on its pin and named in Results.

use crate::workbench::app::veriloga_flow_tests::{CELL, run_plan, wired_device};
use rspice_app_state::state::Tool;

/// A Probe-tool click on a module's pin asks for the current into that pin,
/// shown `I(X1:out)` and asked of the engine as the module's own meter on
/// the port, `@x1[iout]`, as a click on a transistor's pin asks for its own;
/// the next run answers it at the operating point and keeps it as a trace
/// in the transient, where the trace is the probe's alone.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_probe_click_on_a_module_pin_asks_for_the_current_into_it() {
    let (mut user, device) = wired_device();
    // The first Run gives the new project's test the operating point a
    // probe is saved for.
    run_plan(&mut user, &device);
    let instance = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| {
            component
                .library_cell
                .as_ref()
                .is_some_and(|binding| binding.cell == CELL)
        })
        .cloned()
        .expect("the placed instance");
    let symbols = rspice_app_design::schematic::view::schematic_symbol_context(&user.app.state);
    let (_, out) = symbols
        .named_terminal_points(&instance)
        .into_iter()
        .find(|(pin, _)| pin == "out")
        .expect("the instance's out pin");
    user.app.state.model.schematic.arm_tool(Tool::Probe);
    user.settle();
    let canvas = user.expect("Schematic canvas");
    let editor = &user.app.state.model.schematic.session.editor;
    let at = egui::pos2(
        canvas.left() + (editor.pan.0 + f64::from(out.x) * editor.zoom) as f32,
        canvas.top() + (editor.pan.1 + f64::from(out.y) * editor.zoom) as f32,
    );
    user.frame(vec![egui::Event::PointerMoved(at)]);
    user.press(at, egui::PointerButton::Primary);
    user.settle();

    let name = instance.name.clone();
    let shown = format!("I({name}:out)");
    let asked = format!("@{}[iout]", name.to_ascii_lowercase());
    let probes = user
        .app
        .state
        .model
        .schematic
        .document()
        .probes
        .iter()
        .map(|probe| {
            (
                probe.reference.clone(),
                probe.source_expression.clone().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        probes,
        [(shown.clone(), asked.clone())],
        "{:?} at {at:?} on {canvas:?}",
        user.app.state.prompt_text()
    );

    // A transient keeps a terminal current as a trace; an operating point
    // answers it from the point's device report.
    {
        use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
        let plan = user
            .app
            .state
            .model
            .sim_setup
            .analysis_plan
            .as_mut()
            .expect("the test's plan");
        let (id, _) = plan.insert(AnalysisKind::Transient).expect("a transient");
        plan.edit(id, |draft| {
            let AnalysisDraft::Transient(draft) = draft else {
                unreachable!("a transient's draft")
            };
            draft.stop = "10n".into();
            draft.step = "0.1n".into();
        })
        .expect("the transient's times");
    }
    let outcome = run_plan(&mut user, &device);
    let run = user
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .max_by_key(|run| run.id)
        .expect("the run");
    use rspice_app_state::state::AnalysisType;
    for kind in [AnalysisType::DcOp, AnalysisType::Transient] {
        let receipts = run
            .analyses
            .iter()
            .filter(|analysis| analysis.analysis_type == kind)
            .flat_map(|analysis| analysis.saved_output_receipts.iter())
            .filter(|receipt| receipt.source_expression.eq_ignore_ascii_case(&asked))
            .map(|receipt| receipt.status.clone())
            .collect::<Vec<_>>();
        assert!(
            matches!(
                receipts.as_slice(),
                [
                    rspice_results::saved_output::SavedOutputMaterializationStatus::Materialized { .. }
                ]
            ),
            "the {kind:?} answers the pin's current: {receipts:?}\n{}",
            outcome.deck
        );
    }
    // The column the probe reads is listed once, by the probe's name.
    let transient = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == AnalysisType::Transient)
        .expect("the transient");
    let folded = transient.device_columns_shown_by_outputs();
    assert!(
        folded.len() == 1
            && folded
                .iter()
                .all(|column| column.eq_ignore_ascii_case(&asked)),
        "{folded:?}"
    );
    assert!(
        transient
            .waveforms
            .iter()
            .any(|waveform| waveform.name == shown),
        "{:?}",
        transient
            .waveforms
            .iter()
            .map(|waveform| &waveform.name)
            .collect::<Vec<_>>()
    );
}

/// Results names the cell the design places at an instance a run names, and
/// knows the instance for a module's, whose internal nodes it reads as the
/// module's; a name the design places nothing at has none.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn results_knows_the_module_placed_at_an_instance() {
    let (user, _) = wired_device();
    let (digest, cells) = user.app.state.model.occurrence_cells();
    assert!(digest.is_some(), "the design projects");
    assert_eq!(cells.get("x1"), Some(&(CELL.to_owned(), true)));
    assert_eq!(cells.get("x9"), None);
    assert_eq!(cells.get("x1.x2"), None);
}
