//! A run of a design whose parts need models they do not have: refused by
//! the design checks, one finding for each kind of part.

use super::*;
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticInputs;

/// A run with twelve zener diodes and five LEDs that have no model is
/// refused before anything is prepared, and the Problems page lists one
/// finding for each kind, never one for each part, under the one blocker
/// that stands for the design-rule errors.
#[test]
fn a_run_with_parts_that_need_models_lists_one_finding_per_kind() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    as_the_reader_left_the_plan(&mut app.state);
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        root,
        "the run executes the drawing in front of the reader"
    );
    for index in 0..17 {
        let id = app
            .state
            .model
            .schematic
            .add_component(ComponentType::Diode, Point::new(200 * index, 0));
        let part = app
            .state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("the diode is drawn");
        part.name = format!("D{}", index + 1);
        part.value.clear();
        part.symbol_variant = Some(if index < 12 { "zener" } else { "led" }.to_owned());
    }
    app.state.sync_active_schematic_to_workspace();

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let code = rspice_design::drc::DrcViolationType::MissingModel.rule_code();
    let findings = app
        .state
        .model
        .diagnostics
        .batches()
        .filter(|batch| {
            batch.inputs
                == DiagnosticInputs::DesignCheck {
                    subject: root.clone(),
                }
        })
        .flat_map(|batch| batch.records.iter())
        .filter(|record| record.canonical.code.as_ref() == code)
        .map(|record| record.message.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        findings,
        [
            "12 zener diodes have no model, so the design cannot run.",
            "5 LEDs have no model, so the design cannot run.",
        ]
    );
    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report");
    let blockers = report
        .blockers
        .iter()
        .filter(|issue| issue.check == "Design checks")
        .collect::<Vec<_>>();
    assert_eq!(blockers.len(), 1, "{:?}", report.blockers);
    assert!(
        !report
            .blockers
            .iter()
            .any(|issue| issue.observed.contains("D2")),
        "no blocker names a part: {:?}",
        report.blockers
    );
}
