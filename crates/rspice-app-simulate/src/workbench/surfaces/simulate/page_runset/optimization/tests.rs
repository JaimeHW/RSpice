//! Optimization mode through the real store: Use best values writes the
//! last optimization's best point into the variables as one step of Undo.

use std::collections::BTreeMap;

use rspice_app_state::product::ContentDigest;
use rspice_app_state::state::{
    AnalysisResult, AnalysisResultSourceDomain, PreparedRunReceiptInput, PreparedRunTaskReceipt,
    PreparedSourceCheckReceipt,
};
use rspice_simulation_contract::design_variable::{DesignVariable, DesignVariableRange};
use rspice_simulation_contract::run_set::RunMode;

use super::*;
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

/// A session whose test tunes RA and RB from 1 kohm, and whose newest run
/// holds an optimization that found RA = 7.5 kohm and RB = 2.5 kohm.
fn optimized_once() -> (FeatureHarness<SimulateFeature>, SimulationPlanId) {
    let mut harness = SimulateTestHost::harness();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance owns a stable plan");
    let plan_id = plan.id();
    let analysis_id = plan
        .instances()
        .first()
        .expect("the default plan holds one analysis")
        .id();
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
        .expect("a valid variable");
        variable.tunable = true;
        harness
            .model
            .workspace
            .content
            .add_design_variable(plan_id, variable)
            .expect("the plan accepts it");
    }
    harness.model.sim_setup.run_set.mode = RunMode::Optimization;

    let project_revision = harness.model.workspace.content.project.revision();
    let receipt = PreparedRunReceipt::new(PreparedRunReceiptInput {
        source_domain: AnalysisResultSourceDomain::SimulationPlan,
        simulation_plan_id: Some(plan_id),
        project_revision,
        prepared_snapshot_digest: ContentDigest::from_bytes([0x11; 32]),
        source_content_digest: ContentDigest::from_bytes([0x22; 32]),
        source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(ContentDigest::from_bytes(
            [0x33; 32],
        )),
        project_model_sources: Vec::new(),
        specifications: Vec::new(),
        specification_policy: rspice_results::specification::PreparedSpecificationPolicy::default(),
        tasks: vec![
            PreparedRunTaskReceipt::new(
                analysis_id,
                project_revision,
                Vec::new(),
                1,
                ContentDigest::from_bytes([0x44; 32]),
            )
            .expect("a valid task"),
        ],
    })
    .expect("a valid receipt");
    let mut history = AnalysisResult::new(1, AnalysisType::Optimization, "Optimization");
    history.family_metadata = Some(AnalysisResultFamilyMetadata::Optimization {
        iterations: vec![1.0, 2.0],
        best_cost: 0.0,
        best_variables: BTreeMap::from([("RA".to_owned(), 7500.0), ("RB".to_owned(), 2500.0)]),
        best_objectives: Vec::new(),
        best_constraints: Vec::new(),
        converged: true,
    });
    harness
        .model
        .simulation
        .start_prepared_run(receipt)
        .expect("the run starts")
        .add_analysis(history);
    (harness, plan_id)
}

fn values(harness: &FeatureHarness<SimulateFeature>, plan: SimulationPlanId) -> Vec<String> {
    page_variables::variables(&harness.model, plan)
        .iter()
        .map(|variable| format!("{} = {}", variable.name, variable.expression))
        .collect()
}

#[test]
fn use_best_values_writes_the_best_point_into_the_variables_as_one_step_of_undo() {
    let (mut harness, plan) = optimized_once();
    assert!(has_best_values(&harness.model));

    use_best_values(&mut harness.cx());
    assert_eq!(values(&harness, plan), ["RA = 7500", "RB = 2500"]);

    // Both variables come back with one Undo.
    harness.model.undo_simulation_setup();
    assert_eq!(values(&harness, plan), ["RA = 1k", "RB = 1k"]);
}

/// A tunable shared variable is tuned for this test: its best value becomes
/// the test's own, and the shared value every other test reads stays.
#[test]
fn use_best_values_keeps_a_shared_variables_best_value_as_the_tests_own() {
    let (mut harness, plan) = optimized_once();
    let ra = page_variables::variables(&harness.model, plan)[0].id;
    harness
        .model
        .share_variable(plan, ra)
        .expect("RA is shared");
    assert_eq!(values(&harness, plan), ["RB = 1k"]);

    use_best_values(&mut harness.cx());
    assert_eq!(values(&harness, plan), ["RB = 2500", "RA = 7500"]);
    assert_eq!(
        harness.model.sim_setup.shared_variables[0].expression, "1k",
        "the shared value stays"
    );
    harness.model.undo_simulation_setup();
    assert_eq!(values(&harness, plan), ["RB = 1k"], "one Undo");
}

/// A goal's target is read in its output's unit, as a limit is: with the unit
/// or without it, and an M before hertz is mega.
#[test]
fn a_goal_s_target_is_read_in_its_outputs_unit() {
    let mut harness = SimulateTestHost::harness();
    let output = SavedOutputId::new();
    let goal = OptimizationGoal {
        id: "bandwidth".to_owned(),
        output,
        kind: GoalKind::AtLeast,
        target: None,
        weight: 1.0,
    };
    harness.model.sim_setup.run_set.optimization.goals = vec![goal.clone()];
    let rows = [GoalRow {
        id: goal.id.clone(),
        output: Some(OutputChoice {
            id: output,
            name: "BW".to_owned(),
            unit: "Hz".to_owned(),
            limit: None,
        }),
        goal: goal.clone(),
        best: None,
    }];
    let mut target = |text: &str| {
        let typed = OpenCell {
            goal: "bandwidth".to_owned(),
            field: NumberField::Target,
            text: text.to_owned(),
            focus: false,
            refused: None,
        };
        commit_number(&mut harness.cx(), &rows, &typed)
            .map(|()| harness.model.sim_setup.run_set.optimization.goals[0].target)
    };
    for text in ["50MHz", "50 MHz", "50M", "50000k"] {
        assert_eq!(target(text), Ok(Some(50e6)), "{text}");
    }
    assert_eq!(target("fast"), Err("'fast' is not a number.".to_owned()));
}
