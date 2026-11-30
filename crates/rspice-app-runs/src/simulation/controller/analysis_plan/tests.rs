//! Saved-plan preflight and frozen-task integration cases.

use super::*;
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};

#[test]
fn frozen_noise_task_keeps_exact_draft_and_reference_pvt() {
    let mut state = RunTestHost::default();
    state.model.sim_setup.reference_pvt.temperature_celsius = -40.0;
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("stable plan");
    let (noise, _) = plan.insert(AnalysisKind::Noise).expect("noise inserts");
    plan.edit(noise, |draft| {
        let AnalysisDraft::Noise(draft) = draft else {
            panic!("noise draft")
        };
        draft.output = "V(out,ref)".to_owned();
        draft.input = "VSTIM".to_owned();
        draft.sweep = crate::simulation::config::NoiseSweepType::ExplicitFrequencyList;
        draft.explicit_frequencies = "1, 5, 25".to_owned();
        draft.contribution_detail = crate::simulation::config::NoiseContributionDetail::Top20;
        draft.integration_mode = crate::simulation::config::NoiseIntegrationMode::Disabled;
    })
    .expect("noise edits");

    let frozen =
        SimulationController::build_analysis_plan(&state.model.sim_setup).expect("plan freezes");
    let tasks = SimulationController::build_queue_from_plan(&state.model, &frozen)
        .expect("noise plan compiles");
    let task = tasks
        .iter()
        .find(|task| task.instance_id() == noise)
        .expect("noise task");
    assert!(matches!(
        &task.queued_analysis().spec,
        AnalysisSpec::Noise {
            output_node,
            reference_node,
            input_source,
            explicit_frequencies: Some(frequencies),
            contribution_detail: crate::simulation::config::NoiseContributionDetail::Top20,
            integration_mode: crate::simulation::config::NoiseIntegrationMode::Disabled,
            temperature,
            ..
        } if output_node == "out"
            && reference_node == "ref"
            && input_source == "VSTIM"
            && frequencies == &[1.0, 5.0, 25.0]
            && (*temperature - 233.15).abs() < 1.0e-12
    ));
    let Some(AnalysisConfig::Noise(config)) = &task.queued_analysis().config else {
        panic!("noise config retained")
    };
    assert_eq!(config.output_node, "out");
    assert_eq!(config.input_source, "VSTIM");
    assert_eq!(config.num_points, 3);
    assert!((config.temperature_kelvin - 233.15).abs() < 1.0e-12);
}

#[test]
fn frozen_plan_ids_revisions_and_exact_dependency_bindings_reach_prepared_tasks() {
    let mut state = RunTestHost::default();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("new state owns a stable plan");
    let (op, _) = plan
        .insert(AnalysisKind::OperatingPoint)
        .expect("OP inserts");
    let (first_pss, _) = plan.insert(AnalysisKind::Pss).expect("first PSS inserts");
    let (second_pss, _) = plan.insert(AnalysisKind::Pss).expect("second PSS inserts");
    plan.edit(first_pss, |draft| {
        let AnalysisDraft::Pss(draft) = draft else {
            panic!("expected PSS draft");
        };
        draft.fund_freq = "1Meg".to_owned();
        // A driven solve needs a tone, and only the design can name one.
        draft.tone_sources = "VSRC".to_owned();
    })
    .expect("first PSS edits");
    plan.edit(second_pss, |draft| {
        let AnalysisDraft::Pss(draft) = draft else {
            panic!("expected PSS draft");
        };
        draft.fund_freq = "2Meg".to_owned();
        draft.tone_sources = "VSRC".to_owned();
    })
    .expect("second PSS edits");
    plan.bind_dependency(first_pss, AnalysisKind::OperatingPoint, op)
        .expect("first PSS binds OP");
    plan.bind_dependency(second_pss, AnalysisKind::OperatingPoint, op)
        .expect("second PSS binds OP");
    let (pac, _) = plan.insert(AnalysisKind::Pac).expect("PAC inserts");
    // The nearest PSS above it, as a netlist of this test would hand it; the
    // other one is the solve it must not read.
    plan.bind_dependency(pac, AnalysisKind::Pss, second_pss)
        .expect("PAC binds exact second PSS");
    let expected_revision = plan.revision();

    let frozen =
        SimulationController::build_analysis_plan(&state.model.sim_setup).expect("plan freezes");
    let tasks = SimulationController::build_queue_from_plan(&state.model, &frozen)
        .expect("frozen plan compiles");
    let pac_task = tasks
        .iter()
        .find(|task| task.instance_id() == pac)
        .expect("PAC task is present");

    assert_eq!(pac_task.source_revision(), expected_revision);
    assert_eq!(pac_task.dependencies(), &[second_pss]);
    let pac_options = pac_task
        .queued_analysis()
        .spec_options
        .pac
        .as_ref()
        .expect("PAC options compile");
    assert!((pac_options.pss_fundamental_freq - 2.0e6).abs() < 1.0e-6);
    assert!((pac_options.pss_fundamental_freq - 1.0e6).abs() > 1.0);
}

#[test]
fn same_kind_sparameter_instances_freeze_independent_export_policies() {
    let mut state = RunTestHost::default();
    state.model.schematic.session.current_file = Some(std::path::PathBuf::from("rf/duplexer.rsch"));
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("new state owns a stable plan");
    let (v1_id, _) = plan
        .insert(AnalysisKind::SParameter)
        .expect("first S-parameter analysis inserts");
    let (disabled_id, _) = plan
        .insert(AnalysisKind::SParameter)
        .expect("second S-parameter analysis inserts");
    plan.edit(v1_id, |draft| {
        let AnalysisDraft::SParameter(draft) = draft else {
            panic!("expected S-parameter draft");
        };
        draft.touchstone_export = true;
        draft.touchstone_version = 1;
    })
    .expect("first policy edits");
    plan.edit(disabled_id, |draft| {
        let AnalysisDraft::SParameter(draft) = draft else {
            panic!("expected S-parameter draft");
        };
        draft.touchstone_export = false;
        draft.touchstone_version = 2;
    })
    .expect("second policy edits");

    let frozen =
        SimulationController::build_analysis_plan(&state.model.sim_setup).expect("plan freezes");
    let tasks = SimulationController::build_queue_from_plan(&state.model, &frozen)
        .expect("same-kind S-parameter tasks compile");
    let first_policy = tasks
        .iter()
        .find(|task| task.instance_id() == v1_id)
        .and_then(|task| task.touchstone_export_policy())
        .expect("first task freezes an explicit policy");
    let second_policy = tasks
        .iter()
        .find(|task| task.instance_id() == disabled_id)
        .and_then(|task| task.touchstone_export_policy())
        .expect("second task freezes an explicit policy");

    assert_eq!(first_policy.version(), Some(1));
    assert!(first_policy.output_path(4, 1, 2).is_some());
    assert_eq!(second_policy.version(), None);
    assert!(second_policy.output_path(4, 2, 2).is_none());
}
