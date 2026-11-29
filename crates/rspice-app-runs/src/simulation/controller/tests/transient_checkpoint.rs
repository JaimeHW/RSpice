//! Accepted core images cross retention, project recovery, and receiving limits.
use super::*;
use crate::product::{ContentDigest, ObjectRevision, SimulationPlanId};
use crate::state::{CanonicalAnalysisKind, PreparedRunReceipt, PreparedRunTaskReceipt};
use rspice_core::engine::{Engine, TransientCheckpointEncoding, TransientStartupMode};
use rspice_core::{NoAbort, ResourceLimits};
use rspice_formats::project_results::{PersistedField, ProjectSimulationResults};
use rspice_results::transient_checkpoint::{
    TransientCheckpointEvidence, TransientCheckpointLibrary,
};
use rspice_simulation::results::SimulationResult;
use rspice_simulation::transient_checkpoint::TransientCheckpointRequest;
use std::sync::Arc;

const DECK: &str =
    "Checkpoint retention\nV1 in 0 sin(0 1 1meg)\nR1 in out 1k\nC1 out 0 1p\n.tran 1n 20n\n.end\n";

#[test]
fn transient_checkpoint_authored_plan_prepares_captures_and_resumes_native_run() {
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_simulation_contract::tran_checkpoint::TranCheckpointDraft;
    let mut state = super::super::test_execution::monte_carlo::checkpoint_state();
    let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
    let ids: Vec<_> = plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect();
    for id in ids {
        plan.set_enabled(id, false).unwrap();
    }
    let (id, _) = plan.insert(AnalysisKind::Transient).unwrap();
    plan.edit(id, |draft| {
        let AnalysisDraft::Transient(draft) = draft else {
            unreachable!()
        };
        draft.stop = "20n".into();
        draft.step = "1n".into();
        draft.max_step = "1n".into();
        draft.checkpoint = Some(TranCheckpointDraft {
            interval: Some("7n".into()),
            resume: vec![],
        });
    })
    .unwrap();
    let mut controller = SimulationController::new();
    controller.preflight_run_set(&state).unwrap();
    let mut tasks = controller
        .consume_snapshot_for_dispatch(&state)
        .unwrap()
        .into_tasks();
    assert_eq!(tasks.len(), 1);
    let task = tasks.pop_front().unwrap();
    let times = &task.spec_options().tran_checkpoint.as_ref().unwrap().times;
    assert_eq!(times.len(), 3);
    for (actual, expected) in times.iter().zip([7e-9, 14e-9, 20e-9]) {
        assert!((actual - expected).abs() < 1e-23);
    }
    let mut runner = SimulationRunner::new();
    runner
        .start_prepared(
            task.resolve_dependency_artifacts(&Default::default())
                .unwrap(),
            false,
        )
        .unwrap();
    super::super::test_execution::wait_until_finished_unpolled(&runner);
    let image =
        TransientCheckpointEvidence::from_bytes(runner.take_transient_checkpoint().unwrap())
            .unwrap();
    runner.poll_result().unwrap().unwrap();
    assert_eq!(image.accepted_time(), 20e-9);
    state
        .model
        .simulation
        .retained
        .imported_transient_checkpoints
        .insert("accepted".into(), image.clone())
        .unwrap();
    state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .unwrap()
        .edit(id, |draft| {
            let AnalysisDraft::Transient(draft) = draft else {
                unreachable!()
            };
            draft.stop = "40n".into();
            draft.checkpoint.as_mut().unwrap().resume = vec![image.digest()];
        })
        .unwrap();
    controller.preflight_run_set(&state).unwrap();
    let mut tasks = controller
        .consume_snapshot_for_dispatch(&state)
        .unwrap()
        .into_tasks();
    let task = tasks.pop_front().unwrap();
    let request = task.spec_options().tran_checkpoint.as_ref().unwrap();
    assert_eq!(request.resume.as_ref().unwrap().digest(), image.digest());
    assert!(
        request
            .times
            .iter()
            .all(|time| *time > image.accepted_time())
    );
    runner
        .start_prepared(
            task.resolve_dependency_artifacts(&Default::default())
                .unwrap(),
            false,
        )
        .unwrap();
    super::super::test_execution::wait_until_finished_unpolled(&runner);
    let result = runner.poll_result().unwrap().unwrap();
    let SimulationResult::Transient { time, .. } = result else {
        panic!("transient")
    };
    assert_eq!(time.ends(), Some((20e-9, 40e-9)));
    assert_eq!(
        TransientCheckpointEvidence::from_bytes(runner.take_transient_checkpoint().unwrap())
            .unwrap()
            .accepted_time(),
        40e-9
    );
}

/// A run of several points saves every point's state, each on the result
/// of its own point, for a later run to continue each point from.
#[test]
fn a_run_of_several_points_saves_every_points_state() {
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_simulation_contract::tran_checkpoint::TranCheckpointDraft;
    let mut draft = AnalysisDraft::for_kind(AnalysisKind::Transient);
    let AnalysisDraft::Transient(transient) = &mut draft else {
        unreachable!("a transient's draft")
    };
    transient.stop = "20n".into();
    transient.step = "1n".into();
    transient.max_step = "1n".into();
    transient.checkpoint = Some(TranCheckpointDraft {
        interval: Some("7n".into()),
        resume: vec![],
    });
    let host = super::super::test_execution::run_generated_batches(
        super::super::test_execution::pvt::run_set_divider(draft, &["-40", "125"]),
        1,
    );
    let run = host.model.simulation.retained.runs.last().expect("the run");
    let states = run
        .analyses
        .iter()
        .map(|result| {
            result
                .transient_checkpoint
                .as_ref()
                .map(|state| state.accepted_time())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        vec![Some(20e-9); 4],
        "every point kept its state at its stop"
    );
}

fn images() -> Vec<Arc<[u8]>> {
    let (_, images) = Engine::default()
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &rspice_core::Netlist::parse(DECK).unwrap(),
            20e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[7e-9, 14e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    images
        .iter()
        .map(|image| {
            image
                .checkpoint
                .to_bytes(TransientCheckpointEncoding::Packed)
                .unwrap()
                .into()
        })
        .collect()
}

fn fixture() -> (SimulationController, RunTestHost) {
    let provenance = synthetic_result_provenance();
    let receipt = PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
        source_domain: AnalysisResultSourceDomain::SimulationPlan,
        simulation_plan_id: Some(SimulationPlanId::new()),
        project_revision: ObjectRevision::INITIAL,
        prepared_snapshot_digest: provenance.prepared_snapshot_digest(),
        source_content_digest: ContentDigest::from_bytes([21; 32]),
        source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(ContentDigest::from_bytes(
            [22; 32],
        )),
        project_model_sources: Vec::new(),
        specifications: Vec::new(),
        specification_policy: Default::default(),
        tasks: vec![
            PreparedRunTaskReceipt::new(
                provenance.source_instance_id(),
                provenance.source_revision(),
                vec![],
                CanonicalAnalysisKind::Transient.tag(),
                ContentDigest::from_bytes([23; 32]),
            )
            .unwrap(),
        ],
    })
    .unwrap();
    let mut state = RunTestHost::default();
    let run = state.model.simulation.start_run();
    run.restore_provenance(SimulationRunProvenance::Prepared(Box::new(receipt)))
        .unwrap();
    run.mark_running().unwrap();
    let mut controller = SimulationController::new();
    controller.current_run_id = Some(run.id);
    controller.current_analysis_idx = 1;
    controller.total_analyses = 1;
    controller.current_analysis_label = Some("TRAN".into());
    controller.current_provenance = Some(provenance);
    controller.current_execution_limits = Some(ResourceLimits::default());
    controller.current_spec = Some(AnalysisSpec::Transient {
        stop_time: 20e-9,
        step_time: 1e-9,
        start_time: 0.0,
        max_timestep: None,
        uic: false,
    });
    controller.current_spec_options = Some(SpecExecutionOptions {
        tran_checkpoint: Some(TransientCheckpointRequest {
            times: vec![7e-9, 14e-9],
            resume: None,
        }),
        ..Default::default()
    });
    (controller, state)
}

/// A live update draws what it brings and selects nothing. Every update put
/// the running run's newest analysis back on screen, so the reader could not
/// look at another run while this one streamed.
#[test]
fn live_transient_updates_leave_the_run_the_reader_chose_on_screen() {
    let (mut controller, mut state) = fixture();
    let running = controller.current_run_id.unwrap();
    let mut earlier = crate::state::SimulationRun::new(running + 100);
    earlier.lifecycle = crate::state::SimulationRunLifecycle::Completed;
    earlier.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1e-9], vec![0.0, 0.5], "#fff"),
        ]),
    );
    state.model.simulation.retained.runs.push(earlier);
    let update = |controller: &mut SimulationController,
                  state: &mut RunTestHost,
                  samples: usize| {
        let time = (0..samples)
            .map(|index| index as f64 * 1e-10)
            .collect::<Vec<_>>();
        let values: Vec<f64> = time.iter().map(|time| time * 1e7).collect();
        let partial = AnalysisResult::live_transient_partial(1, AnalysisType::Transient, "TRAN")
            .with_provenance(controller.current_provenance.clone().unwrap())
            .with_waveforms(vec![RetainedTrace::new("V(out)", time, values, "#fff")]);
        controller
            .retain_live_transient_analysis(&mut state.model, running, partial, None)
            .unwrap();
    };
    update(&mut controller, &mut state, 2);
    assert!(
        state.model.simulation.select_run(1),
        "the reader turns to the earlier run"
    );

    for samples in 3..103 {
        update(&mut controller, &mut state, samples);
        assert_eq!(state.model.simulation.view.active_run_idx, Some(1));
    }

    assert!(state.model.simulation.select_run(0));
    let version = state.model.simulation.view.data_version;
    update(&mut controller, &mut state, 103);
    assert_eq!(state.model.simulation.view.active_analysis_idx, Some(0));
    assert_ne!(
        state.model.simulation.view.data_version, version,
        "the shown run draws the samples it was sent"
    );
    assert_eq!(state.model.simulation.view.waveforms[0].y.len(), 103);
}

#[test]
fn transient_checkpoint_survives_live_updates_project_recovery_and_terminal_results() {
    let bytes = images();
    for success in [false, true] {
        let (mut controller, mut state) = fixture();
        controller
            .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
            .unwrap();
        let before = state.model.simulation.view.data_version;
        let partial = AnalysisResult::live_transient_partial(1, AnalysisType::Transient, "TRAN")
            .with_provenance(controller.current_provenance.clone().unwrap())
            .with_waveforms(vec![RetainedTrace::new(
                "V(out)",
                vec![0.0, 1e-9],
                vec![0.0, 0.01],
                "#fff",
            )]);
        controller
            .retain_live_transient_analysis(
                &mut state.model,
                controller.current_run_id.unwrap(),
                partial,
                None,
            )
            .unwrap();
        assert_ne!(before, state.model.simulation.view.data_version);
        let retained = state.model.simulation.active_analysis().unwrap();
        assert_eq!(
            retained.transient_checkpoint.as_ref().unwrap().bytes(),
            &*bytes[0]
        );
        let mut without = retained.clone();
        without.transient_checkpoint = None;
        assert_ne!(retained.result_data_digest(), without.result_data_digest());
        assert!(
            retained.retained_storage_bytes()
                >= without.retained_storage_bytes() + bytes[0].len() as u64
        );

        // A later checkpoint keeps the existing live output; a stale one cannot replace it.
        controller
            .retain_transient_checkpoint(&mut state.model, bytes[1].clone())
            .unwrap();
        assert_eq!(
            state
                .model
                .simulation
                .active_analysis()
                .unwrap()
                .waveforms
                .len(),
            1
        );
        assert!(
            controller
                .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
                .is_err()
        );
        let persisted = crate::io::capture_simulation_results(&state.model.simulation);
        persisted.validate().unwrap();
        let loaded: ProjectSimulationResults =
            serde_json::from_str(&serde_json::to_string(&persisted).unwrap()).unwrap();
        let recovered = crate::io::simulation_state_from_results(loaded).unwrap();
        assert_eq!(
            recovered.active_run().unwrap().lifecycle,
            SimulationRunLifecycle::Interrupted
        );
        let recovered_image = recovered
            .active_analysis()
            .unwrap()
            .transient_checkpoint
            .as_ref()
            .unwrap();
        assert_eq!(recovered_image.bytes(), &*bytes[1]);
        let checkpoint = rspice_results::transient_checkpoint::decode_bytes(
            recovered_image.bytes(),
            ResourceLimits::default(),
            &NoAbort,
        )
        .unwrap();
        let original = rspice_core::engine::TransientCheckpoint::from_bytes(&bytes[1]).unwrap();
        let netlist = rspice_core::Netlist::parse(DECK).unwrap();
        let engine = Engine::default();
        let (expected, _) = engine
            .run_tran_resume_with_abort(&netlist, &original, 20e-9, 1e-9, &rspice_core::NoAbort)
            .unwrap();
        let (actual, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 20e-9, 1e-9, &rspice_core::NoAbort)
            .unwrap();
        assert_eq!(actual.time, expected.time);
        assert_eq!(actual.voltages, expected.voltages);
        assert_eq!(actual.branch_currents, expected.branch_currents);

        let terminal = if success {
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
        } else {
            AnalysisResult::failed(1, AnalysisType::Transient, "TRAN", "interrupted")
        }
        .with_provenance(controller.current_provenance.clone().unwrap());
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence_mut(controller.current_run_id.unwrap())
            .unwrap();
        controller
            .retain_analysis_under_current_policy(run, terminal, Samples::ToStore)
            .unwrap();
        assert_eq!(run.analyses.len(), 1);
        assert!(!run.analyses[0].is_live_partial());
        assert_eq!(run.analyses[0].success, success);
        assert_eq!(
            run.analyses[0]
                .transient_checkpoint
                .as_ref()
                .unwrap()
                .bytes(),
            &*bytes[1]
        );
        run.analyses[0].validate_retained_evidence().unwrap();
        assert!(
            controller
                .retain_transient_checkpoint(&mut state.model, bytes[1].clone())
                .is_err()
        );
    }
}

#[test]
fn transient_checkpoint_retention_rejects_unrequested_overbudget_and_incompatible_evidence() {
    let bytes = images();
    let (mut controller, mut state) = fixture();
    controller
        .current_execution_limits
        .as_mut()
        .unwrap()
        .max_external_data_bytes = 1;
    assert!(
        controller
            .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
            .is_err()
    );
    controller.current_execution_limits = Some(ResourceLimits::default());
    controller.current_save_policy = crate::simulation::execution::SavePolicy::PlanOwned {
        output_selection_mode: crate::state::OutputSelectionMode::SaveAll,
        retained_dataset_limit: 10,
        maximum_storage_bytes: 1,
        live_streaming_enabled: true,
        retain_failure_diagnostics: true,
    };
    assert!(
        controller
            .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
            .is_err()
    );
    assert!(
        state
            .model
            .simulation
            .active_run()
            .unwrap()
            .analyses
            .is_empty()
    );
    controller.current_save_policy =
        crate::simulation::execution::SavePolicy::RetainEngineProducedResults;
    let terminal = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
        .with_provenance(controller.current_provenance.clone().unwrap());
    let run = state
        .model
        .simulation
        .retained
        .run_by_sequence_mut(controller.current_run_id.unwrap())
        .unwrap();
    assert!(
        controller
            .retain_analysis_under_current_policy(run, terminal, Samples::ToStore)
            .unwrap_err()
            .contains("without its requested")
    );
    controller
        .current_spec_options
        .as_mut()
        .unwrap()
        .tran_checkpoint
        .as_mut()
        .unwrap()
        .times
        .clear();
    assert!(
        controller
            .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
            .is_err()
    );
    controller
        .current_spec_options
        .as_mut()
        .unwrap()
        .tran_checkpoint
        .as_mut()
        .unwrap()
        .times
        .push(7e-9);
    controller
        .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
        .unwrap();
    let retained = state.model.simulation.active_analysis().unwrap();
    for case in 0..3 {
        let mut invalid = retained.clone();
        match case {
            0 => invalid.analysis_type = AnalysisType::Ac,
            1 => invalid.provenance = None,
            _ => {
                invalid.import_source = Some(rspice_results::result_import::ResultImportSource {
                    source_name: "foreign.raw".into(),
                    format: rspice_results::result_import::ResultImportFormat::SpiceRaw,
                    coordinate: None,
                    family_member: None,
                    event_dump: None,
                })
            }
        }
        assert!(invalid.validate_retained_evidence().is_err());
    }
    let errors = controller.seal_failed_run(
        &mut state.model,
        controller.current_run_id,
        None,
        Some(SimulationRunLifecycle::Aborted),
    );
    assert!(errors.is_empty(), "{errors:?}");
    let retained = state.model.simulation.active_analysis().unwrap();
    assert!(!retained.is_live_partial());
    assert!(retained.transient_checkpoint.is_some());

    // A destination failure can race a successful, still-unpolled solver.
    // Keep the prior image, but fail the task instead of reporting success or
    // misattributing the retention failure to a user cancellation.
    let (mut controller, mut state) = fixture();
    controller.runner = super::super::test_execution::start_manual_deck(DECK);
    super::super::test_execution::wait_until_finished_unpolled(&controller.runner);
    controller
        .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
        .unwrap();
    controller.accept_transient_checkpoint(&mut state.model, Arc::from(&b"corrupt"[..]));
    controller.poll_completion(&mut state, &MockExportWorkflowIo::default());
    let run = state.model.simulation.active_run().unwrap();
    assert_eq!(run.lifecycle, SimulationRunLifecycle::Failed);
    assert!(!run.success);
    assert_eq!(
        run.analyses[0]
            .transient_checkpoint
            .as_ref()
            .unwrap()
            .bytes(),
        &*bytes[0]
    );
    assert!(
        run.analyses[0]
            .error_message
            .as_deref()
            .unwrap()
            .contains("Could not retain transient checkpoint")
    );
}

#[test]
fn transient_checkpoint_project_results_and_import_library_are_content_checked() {
    let bytes = images();
    let (controller, mut state) = fixture();
    controller
        .retain_transient_checkpoint(&mut state.model, bytes[0].clone())
        .unwrap();
    let evidence = state
        .model
        .simulation
        .active_analysis()
        .unwrap()
        .transient_checkpoint
        .clone()
        .unwrap();
    let mut encoded = serde_json::to_value(&evidence).unwrap();
    encoded["digest"] = serde_json::to_value(ContentDigest::from_bytes([0; 32])).unwrap();
    assert!(serde_json::from_value::<TransientCheckpointEvidence>(encoded).is_err());
    let mut corrupted = bytes[0].to_vec();
    *corrupted.last_mut().unwrap() ^= 1;
    assert!(TransientCheckpointEvidence::from_bytes(corrupted.into()).is_err());
    let mut limited = ResourceLimits::default();
    limited.max_result_values = 0;
    assert!(
        TransientCheckpointEvidence::from_bytes_with_limits(bytes[0].clone(), limited, &NoAbort)
            .is_err()
    );

    let original = crate::io::capture_simulation_results(&state.model.simulation);
    let mut null = original.clone();
    null.runs[0].analyses[0].transient_checkpoint = PersistedField::Null;
    assert!(
        null.validate()
            .unwrap_err()
            .contains("null transient checkpoint")
    );

    let mut library = TransientCheckpointLibrary::default();
    assert!(
        library
            .insert_bounded("resume".into(), evidence.clone(), 1)
            .is_err()
    );
    assert!(library.is_empty());
    assert!(library.insert("resume".into(), evidence.clone()).unwrap());
    assert!(
        !library
            .insert("same image".into(), evidence.clone())
            .unwrap()
    );
    let before = library.clone();
    assert!(library.shares_content_with(&before));
    assert!(library.remove(evidence.digest()));
    assert!(!library.shares_content_with(&before));
    // Imported images survive clearing native history and restoring a project.
    let mut state = RunTestHost::default();
    state
        .model
        .simulation
        .retained
        .imported_transient_checkpoints = before;
    let persisted = crate::io::capture_simulation_results(&state.model.simulation);
    assert!(!persisted.is_empty());
    let decoded: ProjectSimulationResults =
        serde_json::from_str(&serde_json::to_string(&persisted).unwrap()).unwrap();
    let restored = crate::io::simulation_state_from_results(decoded).unwrap();
    assert!(restored.retained.runs.is_empty());
    assert_eq!(
        restored
            .retained
            .imported_transient_checkpoints
            .get(evidence.digest()),
        Some(&evidence)
    );
}
