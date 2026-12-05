//! A part swept from the drawing: the run sets it to each value, its results
//! are labelled by the part, and the drawing keeps the value it shows.

use super::*;
use crate::simulation::controller::test_execution::{pvt, run_generated_batch};
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};
use rspice_vocabulary::hierarchy_path::InstancePath;

/// The divider (1.8 V into R1 1k over R2 1k) with one operating point, and
/// the part `part` swept over `values`.
fn divider_sweeping(part: &str, values: &[&str]) -> RunTestHost {
    let mut state = pvt::divider();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    let (analysis, _) = plan
        .insert(AnalysisKind::OperatingPoint)
        .expect("an operating point");
    plan.edit(analysis, |draft| {
        *draft = AnalysisDraft::for_kind(AnalysisKind::OperatingPoint);
    })
    .expect("its settings");
    let mut axis =
        RunSetDimension::new("sweep-part", RunSetDimensionKind::InstanceParameter, values);
    axis.target = AxisTarget::InstanceParameter {
        part: Some(InstancePath::parse(part).expect("a path")),
        parameter: "value".to_owned(),
    };
    state.model.sim_setup.run_set.dimensions = vec![axis];
    state
}

/// R1 swept over 1k, 2k and 4k: three operating points, each labelled by
/// R1's value and each `V(out)` the divider's 1.8 · 1k / (R1 + 1k); the
/// drawing's R1 still reads 1k.
#[test]
fn a_swept_part_runs_at_each_value_and_its_drawing_keeps_its_own() {
    let state = divider_sweeping("/R1", &["1k", "2k", "4k"]);
    let run = run_generated_batch(state.clone(), SimulationRunLifecycle::Completed);

    let mut solved = run
        .analyses
        .iter()
        .map(|analysis| {
            let point = analysis
                .provenance
                .as_ref()
                .and_then(|provenance| provenance.pvt_point())
                .expect("each result is a point of the sweep");
            let swept = point
                .swept_values()
                .iter()
                .map(|value| (value.name.clone(), value.value.clone()))
                .collect::<Vec<_>>();
            let out = analysis
                .waveforms
                .iter()
                .find(|wave| wave.name.eq_ignore_ascii_case("V(out)"))
                .expect("V(out) in the result")
                .y
                .sample(0)
                .expect("a value");
            (swept, out)
        })
        .collect::<Vec<_>>();
    solved.sort_by(|a, b| a.1.total_cmp(&b.1).reverse());
    assert_eq!(solved.len(), 3, "{solved:?}");
    for ((swept, out), (value, ohms)) in
        solved
            .into_iter()
            .zip([("1k", 1e3), ("2k", 2e3), ("4k", 4e3)])
    {
        assert_eq!(swept, [("R1".to_owned(), value.to_owned())]);
        let expected = 1.8 * 1e3 / (ohms + 1e3);
        assert!(
            (out - expected).abs() < 1e-9,
            "R1 = {value}: V(out) = {out}, not {expected}"
        );
    }
    let drawn = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "R1")
        .expect("R1 is drawn");
    assert_eq!(drawn.value, "1k");
}

/// A sweep left behind by a part that is no longer drawn refuses the run,
/// naming the part, before anything runs.
#[test]
fn a_sweep_of_a_part_no_longer_drawn_refuses_the_run_naming_it() {
    let mut state = divider_sweeping("/R7", &["1k", "2k"]);
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    let error =
        SimulationController::build_prepared_snapshot(&state, SimulationRunIntent::SimulateRunSet)
            .expect_err("the run is refused");
    assert!(
        error
            .message()
            .contains("R7 is not in the design any more."),
        "{error}"
    );
}
