//! A restored run's duration is retained evidence, never a new stopwatch.

use super::*;

fn timed_results() -> ProjectSimulationResults {
    let mut run = SimulationRun::new(1);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![1.0, 2.0], "#ffffff"),
        ]),
    );
    seal_legacy_unattributed(&mut run);
    run.mark_running().unwrap();
    run.finish_lifecycle(SimulationRunLifecycle::Completed)
        .unwrap();
    run.timestamp = 1234.5;
    run.elapsed_time = 12.5;
    let mut state = SimulationState::default();
    state.retained.runs.push(run);
    crate::io::capture_simulation_results(&state)
}

#[test]
fn restored_terminal_run_timing_is_unchanged_by_repeated_sealing() {
    for terminal in [
        SimulationRunLifecycle::Completed,
        SimulationRunLifecycle::Failed,
        SimulationRunLifecycle::Aborted,
        SimulationRunLifecycle::Interrupted,
    ] {
        let mut results = timed_results();
        results.runs[0].lifecycle = Some(terminal);
        results.runs[0].success = terminal == SimulationRunLifecycle::Completed;
        let mut restored = crate::io::simulation_state_from_results(results).unwrap();
        let before =
            serde_json::to_value(crate::io::capture_simulation_results(&restored)).unwrap();
        restored.retained.runs[0]
            .finish_lifecycle(terminal)
            .unwrap();
        assert_eq!(restored.retained.runs[0].elapsed_time, 12.5);
        assert_eq!(
            serde_json::to_value(crate::io::capture_simulation_results(&restored)).unwrap(),
            before,
            "re-sealing {terminal:?} changed persisted history"
        );
    }
}

#[test]
fn restored_interrupted_run_timing_does_not_count_time_since_the_old_timestamp() {
    for active in [
        SimulationRunLifecycle::Preparing,
        SimulationRunLifecycle::Running,
        SimulationRunLifecycle::Cancelling,
    ] {
        let mut results = timed_results();
        results.runs[0].lifecycle = Some(active);
        results.runs[0].success = false;
        let mut restored = crate::io::simulation_state_from_results(results).unwrap();
        let run = &mut restored.retained.runs[0];
        assert_eq!(run.lifecycle, SimulationRunLifecycle::Interrupted);
        assert!(!run.success);
        assert_eq!(run.elapsed_time, 12.5);
        run.finish_lifecycle(SimulationRunLifecycle::Interrupted)
            .unwrap();
        assert_eq!(run.elapsed_time, 12.5);
        assert!(run.mark_running().is_err());
    }
}

#[test]
fn a_run_of_negative_duration_is_left_out_of_the_history() {
    let mut libraries = LibraryManager::with_primitives();
    let workspace = ProjectWorkspace::new_bootstrapped(&mut libraries);
    let mut project =
        ProjectSnapshot::new_with_simulation_results(workspace, libraries, timed_results());
    serialize_project_file(&project).unwrap();
    project.file.simulation_results.runs[0].elapsed_time = -0.125;
    let json = serialize_project_file(&project).expect("the project saves all the same");
    let opened = load_project_text(&json, None).expect("the project opens");
    let runs = &opened.file.simulation_results.runs;
    assert_eq!((runs.len(), runs.left_out.len()), (0, 1));
}
