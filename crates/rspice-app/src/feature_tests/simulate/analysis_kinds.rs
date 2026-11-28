//! What an analysis is: temperature and corners belong to the run set, not
//! to an analysis of their own, and a temperature axis on the run set runs
//! every analysis at each of its temperatures.

use rspice_app_runs::simulation::controller::test_execution::{pvt, run_generated_batch};
use rspice_app_state::simulation::plan::AnalysisDraft;
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::drafts::TranSetup;

/// A stored plan that names a temperature sweep or a corner analysis does not
/// load: neither is an analysis a plan can hold.
#[test]
fn a_plan_cannot_hold_a_temperature_or_corner_analysis() {
    use rspice_app_state::simulation::plan::AnalysisKind;

    for stored in ["temp", "corner"] {
        assert!(
            serde_json::from_value::<AnalysisKind>(serde_json::json!(stored)).is_err(),
            "a plan still reads the analysis kind {stored:?}"
        );
    }
    for label in ["Temperature sweep", "Process corners"] {
        assert!(
            AnalysisKind::ALL.iter().all(|kind| kind.label() != label),
            "the catalogue still offers {label:?}"
        );
    }
}

/// The run set is where temperature is stepped: a transient on a plan whose
/// run set steps three temperatures (across two supplies) solves at every
/// one of the six points, each result attributed to its own temperature.
#[test]
fn a_temperature_axis_on_the_run_set_runs_every_point() {
    let state = pvt::run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "100n".into(),
            step: "1n".into(),
            ..Default::default()
        }),
        &["-40", "27", "125"],
    );
    let run = run_generated_batch(state, SimulationRunLifecycle::Completed);

    let mut temperatures: Vec<f64> = run
        .analyses
        .iter()
        .filter_map(|analysis| {
            analysis
                .provenance
                .as_ref()
                .and_then(rspice_results::provenance::AnalysisResultProvenance::pvt_point)
                .map(rspice_results::provenance::AnalysisResultPvtPoint::temperature_celsius)
        })
        .collect();
    temperatures.sort_by(f64::total_cmp);
    assert_eq!(
        temperatures,
        [-40.0, -40.0, 27.0, 27.0, 125.0, 125.0],
        "every supply and temperature point ran once"
    );
}
