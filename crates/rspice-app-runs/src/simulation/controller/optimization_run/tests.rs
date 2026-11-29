//! An optimization run through the real controller and engine: each
//! candidate a run of the test, the best one kept with the history.

use std::time::{Duration, Instant};

use super::*;
use crate::simulation::controller::test_execution::{MockExportWorkflowIo, pvt};
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use crate::state::{DesignVariableQuantity, SavedOutputCompatibility};
use rspice_simulation_contract::design_variable::{DesignVariable, DesignVariableRange};
use rspice_simulation_contract::run_set::{GoalKind, OptimizationGoal};
use rspice_simulation_contract::saved_output::SavedOutput;

/// The divider from 1 V with its resistors at `{RA}` and `{RB}`, one
/// operating point, RA and RB tunable from 100 ohm to 100 kohm starting at
/// 1 kohm, and two outputs: the output voltage and the supply's current.
fn divider_to_size() -> (RunTestHost, SavedOutputId, SavedOutputId) {
    let mut state = pvt::divider();
    for component in &mut state.model.schematic.document_mut_for_test().components {
        match component.name.as_str() {
            "VDD" => "dc=1".clone_into(&mut component.params),
            "R1" => "{RA}".clone_into(&mut component.value),
            "R2" => "{RB}".clone_into(&mut component.value),
            _ => {}
        }
    }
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
    let plan = plan.id();
    for name in ["RA", "RB"] {
        let mut variable = DesignVariable::new(
            name,
            "1k",
            DesignVariableQuantity::Resistance,
            "",
            Some(DesignVariableRange {
                minimum: "100".to_owned(),
                maximum: "100k".to_owned(),
            }),
            true,
        )
        .expect("a well-formed variable");
        variable.tunable = true;
        state
            .model
            .workspace
            .content
            .add_design_variable(plan, variable)
            .expect("the store takes the variable");
    }
    let mut ids = Vec::new();
    for (name, expression) in [("vout", "V(out)"), ("isupply", "I(VDD)")] {
        let output = SavedOutput::new(
            name,
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("a well-formed output");
        ids.push(output.id);
        state
            .model
            .workspace
            .content
            .add_saved_output(plan, output)
            .expect("the store takes the output");
    }
    state.model.sim_setup.run_set.mode = RunMode::Optimization;
    (state, ids[0], ids[1])
}

/// The divider's goals: 0.25 V out, and 100 uA drawn from the supply (its
/// current reads negative, flowing out of the source's positive node).
fn divider_goals(vout: SavedOutputId, isupply: SavedOutputId) -> Vec<OptimizationGoal> {
    vec![
        OptimizationGoal {
            id: "goal-001".into(),
            output: vout,
            kind: GoalKind::Target,
            target: Some(0.25),
            weight: 1.0,
        },
        OptimizationGoal {
            id: "goal-002".into(),
            output: isupply,
            kind: GoalKind::Target,
            target: Some(-100e-6),
            weight: 1.0,
        },
    ]
}

/// Press Run and step the controller until the optimization ends, calling
/// `between` after every frame; the controller, to read what it kept.
fn optimize(
    state: &mut RunTestHost,
    mut between: impl FnMut(&mut RunTestHost, &SimulationController),
) -> SimulationController {
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    state.model.simulation.execution.trigger_simulation = true;
    controller.update(state, &export_io);
    let deadline = Instant::now() + Duration::from_secs(600);
    while controller.has_active_batch() || controller.active_optimization.is_some() {
        assert!(
            Instant::now() < deadline,
            "{}",
            state.model.simulation.execution.status
        );
        std::thread::sleep(Duration::from_millis(1));
        controller.update(state, &export_io);
        between(state, &controller);
    }
    controller
}

/// The one run the optimization kept, and its Optimization analysis.
fn kept(state: &RunTestHost) -> (&SimulationRun, &AnalysisResult) {
    let runs = &state.model.simulation.retained.runs;
    assert_eq!(
        runs.len(),
        1,
        "only the best candidate's run is kept: {}",
        state.model.simulation.execution.status
    );
    let history = runs[0]
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == AnalysisType::Optimization)
        .expect("the run keeps the history");
    (&runs[0], history)
}

fn best_variables(history: &AnalysisResult) -> BTreeMap<String, f64> {
    match history.family_metadata.as_ref() {
        Some(AnalysisResultFamilyMetadata::Optimization { best_variables, .. }) => {
            best_variables.clone()
        }
        other => panic!("no optimization history: {other:?}"),
    }
}

/// A divider sized so it reads 0.25 V and draws 100 uA from 1 V has
/// RA = 7.5 kohm and RB = 2.5 kohm. Local and Global both find them through
/// the real run path, keep only the best candidate's run with the history of
/// every candidate, and the history names the best point.
#[test]
fn local_and_global_size_a_divider_to_its_analytic_answer() {
    for method in [OptimizationMethod::Local, OptimizationMethod::Global] {
        let (mut state, vout, isupply) = divider_to_size();
        let setup = &mut state.model.sim_setup.run_set.optimization;
        setup.method = method;
        setup.steps = 300;
        setup.stop_when_met = false;
        setup.goals = divider_goals(vout, isupply);
        optimize(&mut state, |_, _| {});

        let (run, history) = kept(&state);
        let best = best_variables(history);
        let (ra, rb) = (best["RA"], best["RB"]);
        let candidates = match history.family_metadata.as_ref() {
            Some(AnalysisResultFamilyMetadata::Optimization { iterations, .. }) => iterations.len(),
            _ => 0,
        };
        assert!((ra - 7.5e3).abs() / 7.5e3 < 0.01, "{method:?}: RA = {ra}");
        assert!((rb - 2.5e3).abs() / 2.5e3 < 0.01, "{method:?}: RB = {rb}");
        assert!(candidates <= 300, "{method:?}: {candidates} candidates");
        let indices =
            rspice_results::optimization::history::OptimizationIndices::locate(history, true)
                .expect("Results finds the best point in the history");
        let _ = indices;
        // The kept run is the best candidate's: its operating point reads
        // the divider at the best values.
        let vout_value = reading(run, vout, "vout").expect("vout reads");
        assert!((vout_value - 0.25).abs() < 0.0025, "vout = {vout_value}");
        assert!(
            state
                .model
                .simulation
                .execution
                .status
                .starts_with("Optimization"),
            "{}",
            state.model.simulation.execution.status
        );
    }
}

/// Stop at the third candidate ends the search with the best of the
/// candidates scored so far kept, and the partial candidate scores nothing.
#[test]
fn stop_keeps_the_best_candidate_so_far() {
    let (mut state, vout, isupply) = divider_to_size();
    let setup = &mut state.model.sim_setup.run_set.optimization;
    setup.steps = 300;
    setup.goals = divider_goals(vout, isupply);
    let mut asked = false;
    optimize(&mut state, |state, controller| {
        let scored = controller
            .active_optimization
            .as_ref()
            .map_or(0, |active| active.scored.len());
        if !asked && scored >= 2 && state.model.simulation.execution.has_active_execution() {
            asked = true;
            let execution = &mut state.model.simulation.execution;
            execution.abort_request = execution.active_execution;
            execution.trigger_abort = true;
        }
    });
    assert!(asked, "the search ran long enough to stop");
    let (_, history) = kept(&state);
    let candidates = match history.family_metadata.as_ref() {
        Some(AnalysisResultFamilyMetadata::Optimization { iterations, .. }) => iterations.len(),
        _ => 0,
    };
    assert!(
        (2..=3).contains(&candidates),
        "{candidates} candidates kept"
    );
    assert_eq!(
        state.model.simulation.execution.status,
        "Optimization stopped"
    );
}

/// A goal on an output that reads a waveform rather than one number is
/// refused with the reason, and no run is kept.
#[test]
fn a_goal_that_cannot_be_measured_is_refused_saying_why() {
    let (mut state, _, isupply) = divider_to_size();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    let (transient, _) = plan.insert(AnalysisKind::Transient).expect("a transient");
    let plan = plan.id();
    let output = SavedOutput::new(
        "vtran",
        "V(out)",
        SavedOutputCompatibility::Chosen {
            analyses: vec![transient],
        },
    )
    .expect("a well-formed output");
    let waveform = output.id;
    state
        .model
        .workspace
        .content
        .add_saved_output(plan, output)
        .expect("the store takes the output");
    let setup = &mut state.model.sim_setup.run_set.optimization;
    setup.goals = divider_goals(waveform, isupply);
    optimize(&mut state, |_, _| {});
    assert!(
        state.model.simulation.retained.runs.is_empty(),
        "{}",
        state.model.simulation.execution.status
    );
    let said = state
        .model
        .log_buffer
        .entries()
        .filter(|entry| entry.message.starts_with("Optimization"))
        .last()
        .map(|entry| entry.message.clone())
        .expect("the Console says why");
    assert!(
        said.contains("the start has no cost") && said.contains("vtran is a waveform"),
        "{said}"
    );
}
