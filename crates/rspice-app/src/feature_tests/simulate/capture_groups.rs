//! Capture groups over the whole application: a group's Save override is
//! what the application's run controller hands the run.

use crate::workbench::RSpiceApp;
use rspice_app_simulate::workbench::surfaces::simulate::fixtures::plan_id;
use rspice_app_simulate::workbench::surfaces::simulate::fixtures::seed_capture_group;

/// A group's override is what the run will execute, not a label on a table.
///
/// The projection runs on the route preparation uses, so asserting it here is
/// asserting what the dispatched contracts carry.
#[test]
fn a_capture_group_override_reaches_the_effective_output_the_run_will_use() {
    let mut app = RSpiceApp::test_instance();
    seed_capture_group(&mut app.state.model);
    let payload = app
        .state
        .model
        .workspace
        .content
        .plan_data(plan_id(&app.state.model))
        .cloned()
        .expect("payload");

    let (outputs, _, _) = app
        .simulation_controller
        .effective_saved_outputs_preflight(
            &app.state.model,
            &payload.saved_outputs,
            &payload.capture_groups,
        )
        .expect("the test design resolves an output set");

    let core = outputs
        .iter()
        .find(|output| output.name == "core_n")
        .expect("the grouped output survives selection");
    let edge = outputs
        .iter()
        .find(|output| output.name == "edge_n")
        .expect("the ungrouped output survives selection");
    assert!(
        !core.save,
        "the owning group's override is what the run receives"
    );
    assert!(
        edge.save,
        "and an output no group claims keeps its own contract"
    );
}
