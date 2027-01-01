//! An optimization run through the real controller and engine: each
//! candidate a run of the test, the best one kept with the history.

use std::time::{Duration, Instant};

use super::*;
use crate::simulation::controller::SimulationRunIntent;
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
    assert!(
        state.model.simulation.retained.deleted_runs.is_empty(),
        "a losing candidate is no run a reader deleted, to restore"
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

/// The best candidate's run keeps the test it was made from, with the values
/// the search gave its variables as the run's own: nothing has changed since
/// it when it ends, nor once the test is given those values, and a change to
/// anything else leaves it out of date.
#[test]
fn the_best_candidates_run_is_of_the_test_it_was_made_from() {
    let (mut state, vout, isupply) = divider_to_size();
    let setup = &mut state.model.sim_setup.run_set.optimization;
    setup.steps = 12;
    setup.goals = divider_goals(vout, isupply);
    optimize(&mut state, |_, _| {});
    let (run, history) = kept(&state);
    let (run, best) = (run.run_id, best_variables(history));

    let (_, ran) = state.model.run_setup(run).expect("the run keeps its setup");
    assert_eq!(ran.document.run_set.mode, RunMode::Optimization);
    assert_eq!(ran.variables()[0].expression, "1k", "as the test holds RA");
    let kept_values = &kept(&state).0.setup.as_ref().expect("a setup").variables;
    let ra = kept_values
        .iter()
        .find(|variable| variable.name.eq_ignore_ascii_case("RA"))
        .expect("the run's own RA")
        .value;
    assert!((ra - best["RA"]).abs() <= 1e-12 * ra, "{ra}");

    let changed = |state: &mut RunTestHost| {
        state.model.refresh_kept_setups();
        let changes = state.model.run_changes(run).expect("the run is judged");
        !changes.is_none()
    };
    assert!(!changed(&mut state), "nothing was touched");
    let (plan, _) = state.model.active_plan_revision().expect("a test");
    let tuned = state
        .model
        .variables_of_test(plan)
        .iter()
        .next()
        .map(|ra| ra.id);
    state
        .model
        .workspace
        .content
        .update_design_variable_expressions(plan, &[(tuned.expect("RA"), written(best["RA"]))])
        .expect("the test takes the best value");
    assert!(
        !changed(&mut state),
        "the test holds the value the run found"
    );
    state.model.sim_setup.run_set.optimization.steps = 13;
    assert!(changed(&mut state), "another search");
}

/// The history an optimization keeps is saved and opened with its run, two
/// goals on one output included: the reader finds the candidates and the best
/// values as they were.
#[test]
fn a_projects_file_holds_the_history_of_an_optimization() {
    for two_limits in [false, true] {
        let (mut state, vout, isupply) = divider_to_size();
        let setup = &mut state.model.sim_setup.run_set.optimization;
        setup.steps = 12;
        setup.goals = divider_goals(vout, isupply);
        if two_limits {
            for (goal, kind, limit) in [(0, GoalKind::AtLeast, 0.2), (1, GoalKind::AtMost, 0.3)] {
                setup.goals[goal].output = vout;
                setup.goals[goal].kind = kind;
                setup.goals[goal].target = Some(limit);
            }
        }
        optimize(&mut state, |_, _| {});
        let (run, history) = kept(&state);
        assert_eq!(
            history
                .waveforms
                .iter()
                .filter(|wave| wave.name.contains("vout"))
                .count(),
            1,
            "vout has one signal"
        );

        let results = crate::io::capture_simulation_results(&state.model.simulation);
        assert_eq!(results.validate(), Ok(()));
        let text = serde_json::to_string(&results).expect("the results encode");
        let opened = crate::io::simulation_state_from_results(
            serde_json::from_str(&text).expect("the results read"),
        )
        .expect("the history opens");
        assert_eq!(opened.retained.left_out_runs.len(), 0);
        let again = &opened.retained.runs[0];
        assert_eq!(again.run_id, run.run_id);
        assert_eq!(again.analyses.len(), run.analyses.len());
        let reopened = again.analyses.last().expect("the history");
        assert_eq!(reopened.result_data_digest(), history.result_data_digest());
        assert_eq!(best_variables(reopened), best_variables(history));
    }
}

/// Stop at the third candidate, whether its run goes or is still being
/// prepared, ends the search with the best of the candidates scored so far
/// kept, and the partial candidate scores nothing.
#[test]
fn stop_keeps_the_best_candidate_so_far() {
    for preparing in [false, true] {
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
            let simulation = &mut state.model.simulation;
            if !asked
                && scored >= 2
                && simulation.execution.preparing_candidate == preparing
                && simulation.can_request_abort_active_run()
            {
                asked = true;
                simulation.request_abort_active_run().expect("it stops");
                assert!(simulation.cancellation_is_pending());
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
}

/// The divider test set to Optimization and a copy of it set to its corners
/// and sweeps, in the tests list's order, with the copy open.
fn a_search_and_a_run() -> (RunTestHost, [SimulationPlanId; 2]) {
    let (mut state, vout, isupply) = divider_to_size();
    state.model.sim_setup.run_set.optimization.goals = divider_goals(vout, isupply);
    let search = state.model.sim_setup.stable_analysis_plan().unwrap().id();
    let plain = state
        .model
        .duplicate_test(search, "As drawn")
        .expect("the test duplicates and opens");
    state.model.sim_setup.run_set.mode = RunMode::SweepsAndCorners;
    (state, [search, plain])
}

/// Start `tests` as the enabled tests and step the controller until they
/// have ended, calling `between` after every frame.
fn run_tests(
    state: &mut RunTestHost,
    tests: &[SimulationPlanId],
    mut between: impl FnMut(&mut RunTestHost, &SimulationController),
) {
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller
        .prepare_and_start_tests(state, tests)
        .expect("the tests start");
    let deadline = Instant::now() + Duration::from_secs(600);
    while controller.has_active_batch() || controller.active_campaign.is_some() {
        assert!(
            Instant::now() < deadline,
            "{}",
            state.model.simulation.execution.status
        );
        std::thread::sleep(Duration::from_millis(1));
        controller.update(state, &export_io);
        between(state, &controller);
    }
}

/// An enabled test set to Optimization is optimized, each candidate a run of
/// that test, and the test after it runs once the search has ended.
#[test]
fn an_enabled_test_set_to_optimization_is_optimized_in_its_turn() {
    let (mut state, [search, plain]) = a_search_and_a_run();

    run_tests(&mut state, &[search, plain], |_, _| {});

    let mut runs = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .collect::<Vec<_>>();
    runs.sort_by_key(|run| run.id);
    let ran = runs
        .iter()
        .map(|run| {
            let place = run.campaign_membership().expect("one of the enabled tests");
            let optimized = run
                .analyses
                .iter()
                .any(|analysis| analysis.analysis_type == AnalysisType::Optimization);
            (
                run.prepared_receipt()
                    .and_then(|receipt| receipt.simulation_plan_id()),
                place.member_index(),
                optimized,
                run.success,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ran,
        [(Some(search), 1, true, true), (Some(plain), 2, false, true)],
        "the best candidate of the search, and the run after it"
    );
    assert_eq!(
        state.model.simulation.execution.status,
        "Enabled tests finished"
    );
}

/// Stop pressed during the search of an enabled test ends the search and
/// starts none of the tests after it, whether a candidate runs or is being
/// prepared.
#[test]
fn stop_during_an_enabled_tests_search_ends_the_tests_after_it() {
    for preparing in [false, true] {
        let (mut state, tests) = a_search_and_a_run();
        let mut asked = false;
        run_tests(&mut state, &tests, |state, controller| {
            let scored = controller
                .active_optimization
                .as_ref()
                .map_or(0, |active| active.scored.len());
            let simulation = &mut state.model.simulation;
            if !asked
                && scored >= 2
                && simulation.execution.preparing_candidate == preparing
                && simulation.can_request_abort_active_run()
            {
                asked = true;
                simulation.request_abort_active_run().expect("it stops");
            }
        });
        assert!(asked, "the search ran long enough to stop");
        let runs = &state.model.simulation.retained.runs;
        assert_eq!(runs.len(), 1, "only the search's best run");
        assert_eq!(
            state.model.simulation.execution.status,
            "Enabled tests stopped"
        );
    }
}

/// Every candidate is the design and the test as they stood at Run: a part
/// changed while the search runs, and another test opened, change none of
/// them and do not end it.
#[test]
fn a_search_keeps_to_the_design_and_the_test_it_started_from() {
    let (mut state, vout, isupply) = divider_to_size();
    let setup = &mut state.model.sim_setup.run_set.optimization;
    setup.steps = 300;
    setup.stop_when_met = false;
    setup.goals = divider_goals(vout, isupply);
    let mut edited = false;
    optimize(&mut state, |state, controller| {
        let scored = controller
            .active_optimization
            .as_ref()
            .map_or(0, |active| active.scored.len());
        if !edited && scored >= 2 {
            edited = true;
            for component in &mut state.model.schematic.document_mut_for_test().components {
                if component.name == "R1" {
                    "{10*RA}".clone_into(&mut component.value);
                }
            }
            state.sync_active_schematic_to_workspace();
            let another = state.model.add_test("Another").expect("a new test");
            state.model.open_test(another).expect("it opens");
        }
    });
    assert!(edited, "the search ran long enough to edit");
    assert_eq!(
        state.model.simulation.execution.status,
        "Optimization complete"
    );
    let best = best_variables(kept(&state).1);
    let (ra, rb) = (best["RA"], best["RB"]);
    assert!((ra - 7.5e3).abs() / 7.5e3 < 0.01, "RA = {ra}");
    assert!((rb - 2.5e3).abs() / 2.5e3 < 0.01, "RB = {rb}");
}

/// A goal on an output that reads a waveform rather than one number is
/// refused in a notice that gives the reason, and no run is kept.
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
    let said = format!("{:?}", state.model.notices);
    assert!(
        said.contains("Optimization stopped")
            && said.contains("The first candidate has no cost: vtran is a waveform")
            && said.contains("for example max(V(out))"),
        "{said}"
    );
}

/// Whether the history the best run keeps says the search converged, and how
/// many candidates it holds.
fn ended(history: &AnalysisResult) -> (bool, usize) {
    match history.family_metadata.as_ref() {
        Some(AnalysisResultFamilyMetadata::Optimization {
            converged,
            iterations,
            ..
        }) => (*converged, iterations.len()),
        other => panic!("no optimization history: {other:?}"),
    }
}

/// The last line the Console took.
fn last_line(state: &RunTestHost) -> String {
    state
        .model
        .log_buffer
        .entries()
        .last()
        .expect("the ending is logged")
        .message
        .clone()
}

/// The start meets the one goal that states a number, and the other is to
/// minimize the current drawn: the search goes on and lowers it, though it
/// is set to stop once every goal is met. With the first goal alone it stops
/// at the start.
#[test]
fn a_goal_to_minimize_keeps_the_search_going() {
    let (mut state, vout, isupply) = divider_to_size();
    let setup = &mut state.model.sim_setup.run_set.optimization;
    setup.steps = 40;
    assert!(setup.stop_when_met, "a new run set stops once it is met");
    setup.goals = divider_goals(vout, isupply);
    setup.goals[0].kind = GoalKind::AtLeast;
    // The current reads negative: the larger it is, the less is drawn.
    setup.goals[1].kind = GoalKind::Maximize;
    setup.goals[1].target = None;
    let alone = vec![setup.goals[0].clone()];
    optimize(&mut state, |_, _| {});
    let (run, history) = kept(&state);
    let (_, candidates) = ended(history);
    assert!(candidates > 1, "{candidates} candidates");
    let drawn = -reading(run, isupply, "isupply").expect("isupply reads");
    assert!(
        drawn < 0.9 * 0.5e-3,
        "the start draws 500 uA, the best {drawn}"
    );
    let line = last_line(&state);
    assert!(
        line.contains("the best meets every goal that states a number"),
        "{line}"
    );

    let (mut state, vout, _) = divider_to_size();
    let setup = &mut state.model.sim_setup.run_set.optimization;
    setup.steps = 40;
    setup.goals = alone;
    setup.goals[0].output = vout;
    optimize(&mut state, |_, _| {});
    assert_eq!(ended(kept(&state).1), (true, 1));
    assert_eq!(
        last_line(&state),
        "Optimization met every goal after 1 candidate."
    );
}

/// A search that is still improving when its last step is taken says in a
/// notice that the steps ran out, and its history does not claim that it converged.
#[test]
fn a_search_that_runs_out_of_steps_says_so() {
    let (mut state, vout, isupply) = divider_to_size();
    let setup = &mut state.model.sim_setup.run_set.optimization;
    setup.steps = 4;
    setup.goals = divider_goals(vout, isupply);
    optimize(&mut state, |_, _| {});
    assert_eq!(ended(kept(&state).1), (false, 4));
    let said = format!("{:?}", state.model.notices);
    assert!(
        said.contains("Optimization used every step")
            && said.contains(
                "It had not settled after 4 steps; the best is kept. Raise Steps to go on."
            ),
        "{said}"
    );
}
