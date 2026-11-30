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

/// While a run goes, an analysis is running while a task of it has started
/// and its result is not kept yet, beside another analysis or alone, and
/// queued while none of its tasks still to solve has started.
#[test]
fn analyses_solving_together_are_each_running_and_one_not_started_is_queued() {
    use crate::simulation::controller::SimulationController;
    use crate::simulation::controller::test_execution::{
        MockExportWorkflowIo, pvt::run_set_divider,
    };
    use rspice_app_state::state::SimulationRunIntent;
    use rspice_app_state::time_compat::Instant;
    use rspice_app_state::workbench::preferences::ScalarPreference;
    use rspice_simulation_contract::drafts::TranSetup;

    let long = || {
        AnalysisDraft::Transient(TranSetup {
            stop: "20m".into(),
            step: "1u".into(),
            ..Default::default()
        })
    };
    let mut host = run_set_divider(long(), &["27", "125"]);
    host.model
        .preferences
        .set_scalar(ScalarPreference::SimultaneousTasks, 2)
        .expect("the count is one the preference holds");
    // Three transients, each at the nominal point alone: one task each.
    let plan = host.model.sim_setup.analysis_plan.as_mut().unwrap();
    let first = plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == AnalysisKind::Transient && instance.enabled())
        .expect("the fixture's transient")
        .id();
    let mut transients = vec![first];
    for _ in 0..2 {
        let (added, _) = plan
            .insert(AnalysisKind::Transient)
            .expect("a transient inserts");
        plan.edit(added, |draft| *draft = long())
            .expect("the transient takes its settings");
        transients.push(added);
    }
    for id in &transients {
        plan.set_run_at(*id, AnalysisRunAt::NominalPoint)
            .expect("the transient runs at the nominal point");
    }
    host.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    host.sync_active_schematic_to_workspace();
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&host)
        .expect("prepare the fixture plan");
    host.model.simulation.execution.trigger_simulation = true;

    // Two solve at once where the machine has the cores, the third waiting.
    let at_once = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(2);
    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    let mut under_way = None;
    while !host
        .model
        .simulation
        .retained
        .runs
        .first()
        .is_some_and(|run| run.lifecycle.is_terminal())
    {
        assert!(Instant::now() < deadline, "fixture batch timed out");
        controller.update(&mut host, &export_io);
        if under_way.is_none() && host.model.simulation.execution.started_tasks.len() >= at_once {
            under_way = Some((
                host.model.simulation.execution.started_tasks.len(),
                rows(&host.model),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let (started, shown) = under_way.expect("the run was seen with its first tasks started");
    assert_eq!(
        started, at_once,
        "the first frame starts as many as solve at once"
    );
    let states = transients
        .iter()
        .map(|id| row(&shown, *id).last_run)
        .collect::<Vec<_>>();
    let running = states
        .iter()
        .filter(|state| **state == LastRun::Running)
        .count();
    let queued = states
        .iter()
        .filter(|state| **state == LastRun::Queued)
        .count();
    assert_eq!(
        (running, queued),
        (at_once, 3 - at_once),
        "each analysis solving is running and each not started is queued: {states:?}"
    );
    let ended = rows(&host.model);
    for id in &transients {
        assert!(
            matches!(row(&ended, *id).last_run, LastRun::Passed(_)),
            "{:?}",
            row(&ended, *id).last_run
        );
    }
}
