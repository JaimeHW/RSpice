//! A test that saves only its outputs, and the analyses none of them is read
//! from.

use super::engine::add_operating_point;
use super::startup::rc;
use super::*;
use rspice_app_state::product::AnalysisInstanceId;
use rspice_app_state::simulation::plan::AnalysisKind;
use rspice_app_state::state::{
    OutputSelectionMode, PreflightAdvisory, SavedOutput, SavedOutputCompatibility,
};

/// What the whole check says of analyses that keep no waveform.
fn said(app: &mut RSpiceApp) -> Vec<PreflightAdvisory> {
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let report = app.state.runs.preflight.report.as_ref().expect("a report");
    assert!(report.blockers.is_empty(), "{:#?}", report.blockers);
    report
        .advisories
        .iter()
        .filter(|advisory| advisory.about.0 == "unsaved-analyses")
        .cloned()
        .collect()
}

/// A run that saves only its outputs solves an analysis no output is read
/// from and keeps no waveform of it: the check says so once for the test,
/// names each such analysis and opens Outputs. An operating point keeps its
/// values, so it is not one of them, and a test that saves everything has
/// none.
#[test]
fn a_test_that_saves_selected_only_is_told_which_analyses_keep_no_waveform() {
    let mut app = rc();
    add_operating_point(&mut app.state);
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .unwrap();
    let (second, _) = plan.insert(AnalysisKind::Transient).unwrap();
    plan.set_enabled(second, true).unwrap();
    let plan_id = plan.id();
    let transients = plan
        .instances()
        .iter()
        .enumerate()
        .filter(|(_, instance)| instance.kind() == AnalysisKind::Transient)
        .map(|(index, instance)| (instance.id(), plan.instance_list_label(index).unwrap()))
        .collect::<Vec<(AnalysisInstanceId, String)>>();
    let [(first, first_name), (_, second_name)] = transients.as_slice() else {
        panic!("two transients: {transients:?}");
    };
    assert!(said(&mut app).is_empty(), "everything is saved");

    app.state.model.sim_setup.save_policy.output_selection_mode = OutputSelectionMode::ExplicitOnly;
    let both = said(&mut app);
    let [both] = both.as_slice() else {
        panic!("one finding for the test: {both:?}");
    };
    assert_eq!(
        both.message,
        format!(
            "No output is read from {first_name} and {second_name}. Save is set to Selected \
             only, so the run keeps none of their waveforms."
        )
    );
    assert_eq!(
        both.remediation,
        Some(PreflightRemediation::SavedOutput { name: None })
    );

    let output = SavedOutput::new("vout", "V(out)", SavedOutputCompatibility::only(*first));
    app.state
        .model
        .workspace
        .content
        .add_saved_output(plan_id, output.unwrap())
        .expect("the test takes the output");
    let one = said(&mut app);
    assert!(
        matches!(one.as_slice(), [one]
            if one.message.contains(&format!("No output is read from {second_name}."))),
        "{one:?}"
    );
}
