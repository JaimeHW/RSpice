//! What the Analyses list shows of a test's plan and of its newest run.

use super::*;
use crate::workbench::simulate::test_host::SimulateTestHost;

fn rows(model: &Model) -> Vec<ListRow> {
    let participation = participation::PlanParticipation::resolve(model);
    list_rows(model, &participation).expect("the plan is stable")
}

fn row(rows: &[ListRow], id: AnalysisInstanceId) -> ListRow {
    rows.iter()
        .find(|row| row.id == id)
        .cloned()
        .expect("the analysis has a row")
}

#[test]
fn a_dependent_hangs_under_the_analysis_it_uses_and_the_rest_keep_plan_order() {
    let mut harness = SimulateTestHost::harness();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    let existing = plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    let (op, _) = plan
        .insert(AnalysisKind::OperatingPoint)
        .expect("OP inserts");
    let (pss, _) = plan.insert(AnalysisKind::Pss).expect("PSS inserts");
    plan.edit(pss, |draft| {
        if let AnalysisDraft::Pss(draft) = draft {
            draft.tone_sources = "VSRC".to_owned();
        }
    })
    .expect("the PSS names its tone");
    let (tran, _) = plan
        .insert(AnalysisKind::Transient)
        .expect("transient inserts");
    let (pac, _) = plan.insert(AnalysisKind::Pac).expect("PAC inserts");
    plan.bind_dependency(pac, AnalysisKind::Pss, pss)
        .expect("PAC binds its PSS");

    let shown = rows(&harness.model);
    let order = shown
        .iter()
        .map(|row| row.id)
        .filter(|id| !existing.contains(id))
        .collect::<Vec<_>>();
    assert_eq!(order, [op, pss, pac, tran]);
    assert_eq!(row(&shown, pac).hang, Some((1, false)));
    assert_eq!(row(&shown, pss).hang, None);
    assert_eq!(row(&shown, tran).hang, None);
}

#[test]
fn runs_at_and_last_run_read_the_plan_and_the_newest_run() {
    use crate::simulation::controller::test_execution::{
        pvt::run_set_divider, run_generated_batches,
    };
    use rspice_simulation_contract::drafts::TranSetup;

    let mut state = run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "100n".into(),
            step: "1n".into(),
            ..Default::default()
        }),
        &["27", "125"],
    );
    let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
    let tran = plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == AnalysisKind::Transient && instance.enabled())
        .expect("the fixture's transient")
        .id();
    let (op, _) = plan
        .insert(AnalysisKind::OperatingPoint)
        .expect("OP inserts");
    plan.set_run_at(op, AnalysisRunAt::NominalPoint)
        .expect("the OP runs at the nominal point");

    let points = participation::PlanParticipation::resolve(&state.model)
        .point_keys
        .len();
    assert!(points > 1, "the fixture declares a run set");
    let before = rows(&state.model);
    assert_eq!(row(&before, tran).runs_at, format!("All {points}"));
    assert_eq!(row(&before, op).runs_at, "Nominal");
    assert_eq!(row(&before, tran).last_run, LastRun::NotRun);

    let state = run_generated_batches(state, 1);
    let after = rows(&state.model);
    assert!(
        matches!(row(&after, tran).last_run, LastRun::Passed(_)),
        "{:?}",
        row(&after, tran).last_run
    );
    assert!(
        matches!(row(&after, op).last_run, LastRun::Passed(_)),
        "{:?}",
        row(&after, op).last_run
    );
}

/// Tasks run one at a time, so while a run goes one analysis at most is
/// running: one with points done and points still to come waits.
#[test]
fn a_run_under_way_shows_one_analysis_running() {
    use crate::simulation::controller::SimulationController;
    use crate::simulation::controller::test_execution::{
        MockExportWorkflowIo, pvt::run_set_divider,
    };
    use rspice_app_state::state::SimulationRunIntent;
    use rspice_app_state::time_compat::Instant;
    use rspice_simulation_contract::drafts::TranSetup;

    let mut host = run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "100n".into(),
            step: "1n".into(),
            ..Default::default()
        }),
        &["27", "125"],
    );
    let plan = host.model.sim_setup.analysis_plan.as_mut().unwrap();
    plan.insert(AnalysisKind::OperatingPoint)
        .expect("OP inserts");
    host.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    host.sync_active_schematic_to_workspace();
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&host)
        .expect("prepare the fixture plan");
    host.model.simulation.execution.trigger_simulation = true;
    controller.update(&mut host, &export_io);
    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    let ended = |host: &crate::simulation::controller::test_host::RunTestHost| {
        host.model
            .simulation
            .retained
            .runs
            .first()
            .is_some_and(|run| run.lifecycle.is_terminal())
    };
    let mut under_way = Vec::new();
    while !ended(&host) {
        assert!(Instant::now() < deadline, "fixture batch timed out");
        let done = host
            .model
            .simulation
            .retained
            .runs
            .first()
            .map_or(0, |run| {
                run.analyses
                    .iter()
                    .filter(|result| !result.is_live_partial())
                    .count()
            });
        if done > 0 {
            under_way.push(
                rows(&host.model)
                    .into_iter()
                    .map(|row| row.last_run)
                    .collect::<Vec<_>>(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        controller.update(&mut host, &export_io);
    }
    assert!(
        !under_way.is_empty(),
        "the run was seen after its first task"
    );
    for states in &under_way {
        let running = states
            .iter()
            .filter(|state| **state == LastRun::Running)
            .count();
        assert!(running <= 1, "one task runs at a time: {states:?}");
    }
}
