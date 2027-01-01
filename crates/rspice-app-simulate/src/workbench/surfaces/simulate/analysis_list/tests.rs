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

/// A row moves among the rows that hang from the same analysis, what hangs
/// from it with it, and one that uses another stays under that one.
#[test]
fn an_analysis_moves_with_what_uses_it_and_stays_under_what_it_uses() {
    use super::order::{Stays, moved};
    use crate::simulation::plan::SimulationPlan;

    let mut plan = SimulationPlan::empty();
    let [op, pss, pac, tran] = [
        AnalysisKind::OperatingPoint,
        AnalysisKind::Pss,
        AnalysisKind::Pac,
        AnalysisKind::Transient,
    ]
    .map(|kind| plan.insert(kind).expect("the analysis inserts").0);
    plan.edit(pss, |draft| {
        if let AnalysisDraft::Pss(draft) = draft {
            draft.tone_sources = "VSRC".to_owned();
        }
    })
    .expect("the PSS names its tone");
    plan.bind_dependency(pac, AnalysisKind::Pss, pss)
        .expect("PAC binds its PSS");
    let shown = |plan: &SimulationPlan| {
        display_order(plan)
            .into_iter()
            .map(|(index, ..)| plan.instances()[index].id())
            .collect::<Vec<_>>()
    };
    let went = |id, step| {
        moved(&plan, id, step)
            .map(|moved| shown(&moved.plan))
            .map_err(|stays| (matches!(stays, Stays::AtTheEnd(_)), stays.reason()))
    };

    assert_eq!(went(op, Step::Down), Ok(vec![pss, pac, op, tran]));
    assert_eq!(went(pss, Step::Down), Ok(vec![op, tran, pss, pac]));
    assert_eq!(went(pss, Step::Up), Ok(vec![pss, pac, op, tran]));
    assert_eq!(went(tran, Step::Onto(op)), Ok(vec![tran, op, pss, pac]));
    assert_eq!(went(op, Step::Onto(tran)), Ok(vec![pss, pac, tran, op]));
    assert_eq!(
        went(op, Step::Onto(pac)),
        Ok(vec![pss, pac, op, tran]),
        "a row under another stands for that one"
    );
    assert_eq!(went(pss, Step::Onto(pac)), Ok(vec![op, pss, pac, tran]));

    let name = |id| plan.instance(id).expect("it stands").display_name();
    let under = format!("{} uses {} and stays under it.", name(pac), name(pss));
    for step in [Step::Up, Step::Down, Step::Onto(op), Step::Onto(tran)] {
        assert_eq!(went(pac, step), Err((false, under.clone())), "{step:?}");
    }
    let end = |id, which| {
        Err::<Vec<AnalysisInstanceId>, _>((
            true,
            format!("{} is the {which} in the list already.", name(id)),
        ))
    };
    assert_eq!(went(op, Step::Up), end(op, "first"));
    assert_eq!(went(tran, Step::Down), end(tran, "last"));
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

/// An analysis the test's newest run left out reads how it ran in the run
/// before, as it does after a run of some of the test's tasks again.
#[test]
fn an_analysis_the_newest_run_left_out_reads_the_run_that_ran_it() {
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
    let mut state = run_generated_batches(state, 1);
    state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .unwrap()
        .set_enabled(op, false)
        .expect("the OP switches off");
    let state = run_generated_batches(state, 1);

    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 2, "the second run is kept beside the first");
    let holds_op = |run: &crate::state::SimulationRun| {
        run.analyses.iter().any(|result| {
            result
                .provenance()
                .is_some_and(|provenance| provenance.authored_source_instance_id() == op)
        })
    };
    assert!(!holds_op(&runs[0]) && holds_op(&runs[1]));
    let shown = rows(&state.model);
    for id in [tran, op] {
        assert!(
            matches!(row(&shown, id).last_run, LastRun::Passed(_)),
            "{:?}",
            row(&shown, id).last_run
        );
    }
}

/// How the analyses last ran is read again once a run, the plan or the tasks
/// that have started change, and kept while none of them does.
#[test]
fn how_the_analyses_last_ran_is_kept_until_a_run_changes() {
    use crate::simulation::controller::test_execution::{
        pvt::run_set_divider, run_generated_batches,
    };
    use rspice_simulation_contract::drafts::TranSetup;
    use std::sync::Arc;

    let state = run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "100n".into(),
            step: "1n".into(),
            ..Default::default()
        }),
        &["27", "125"],
    );
    let mut state = run_generated_batches(state, 1);
    let ctx = egui::Context::default();
    let read = |model: &Model| {
        let plan = model.sim_setup.stable_analysis_plan().expect("stable plan");
        kept_last_runs(&ctx, model, plan)
    };
    let first = read(&state.model);
    assert!(
        first
            .iter()
            .any(|(_, state)| matches!(state, LastRun::Passed(_)))
    );
    assert!(Arc::ptr_eq(&first, &read(&state.model)), "nothing changed");

    state.model.simulation.retained.runs[0].analyses[0].success = false;
    let failed = read(&state.model);
    assert!(
        failed
            .iter()
            .any(|(_, state)| matches!(state, LastRun::Failed(_)))
    );
    state.model.simulation.retained.runs.clear();
    assert!(read(&state.model).is_empty());
}

/// A task run again in its run a minute after the run ended counts the time
/// it took toward its analysis, and the results kept before it keep theirs.
#[test]
fn a_task_run_again_in_its_run_counts_only_its_own_time() {
    use crate::simulation::controller::test_execution::{
        pvt::run_set_divider, run_generated_batches,
    };
    use rspice_simulation_contract::drafts::TranSetup;

    let state = run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "100n".into(),
            step: "1n".into(),
            ..Default::default()
        }),
        &["27", "125"],
    );
    let mut state = run_generated_batches(state, 1);
    let run = &mut state.model.simulation.retained.runs[0];
    let start = run.timestamp;
    // Each result took a second, and the first ran again a minute on,
    // taking two.
    for (index, result) in run.analyses.iter_mut().enumerate() {
        result.timestamp = start + (index + 1) as f64;
    }
    run.analyses[0].timestamp = start + 62.0;
    let again = run.analyses[0]
        .provenance()
        .expect("a prepared result")
        .source_instance_id();
    run.reruns.push(rspice_results::run::RunRerun {
        started: start + 60.0,
        ended: start + 62.0,
        tasks: vec![again],
    });

    let shown = rows(&state.model);
    let times = shown
        .iter()
        .filter_map(|row| match row.last_run {
            LastRun::Passed(seconds) => Some(seconds),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(!times.is_empty());
    assert!(
        times.iter().all(|seconds| (1.0..=20.0).contains(seconds)),
        "{times:?}"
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

/// A transient solving when Stop is pressed reads running until its run
/// ends, then stopped with how long it ran, as the Runs tab says it, whether
/// or not the run kept what it had plotted. No analysis of an ended run is
/// running.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_analysis_solving_when_its_run_is_stopped_reads_stopped_with_its_time() {
    use crate::simulation::controller::SimulationController;
    use crate::simulation::controller::test_execution::{
        MockExportWorkflowIo, pvt::run_set_divider,
    };
    use rspice_app_state::state::SimulationRunIntent;
    use rspice_app_state::time_compat::Instant;
    use rspice_simulation_contract::drafts::TranSetup;

    let mut host = run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "2".into(),
            step: "1u".into(),
            ..Default::default()
        }),
        &["27", "125"],
    );
    let plan = host.model.sim_setup.analysis_plan.as_mut().unwrap();
    let tran = plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == AnalysisKind::Transient && instance.enabled())
        .expect("the fixture's transient")
        .id();
    plan.set_run_at(tran, AnalysisRunAt::NominalPoint)
        .expect("the transient runs at the nominal point");
    host.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    host.sync_active_schematic_to_workspace();
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&host)
        .expect("prepare the fixture plan");
    host.model.simulation.execution.trigger_simulation = true;

    // Until the transient's task has started.
    let deadline = Instant::now() + std::time::Duration::from_secs(120);
    while row(&rows(&host.model), tran).last_run != LastRun::Running {
        assert!(Instant::now() < deadline, "the transient never started");
        controller.update(&mut host, &export_io);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let solving = controller
        .current_provenance
        .clone()
        .expect("the running task's identity");

    host.model
        .simulation
        .request_abort_active_run()
        .expect("the run is stoppable");
    let ended = |model: &Model| {
        model
            .simulation
            .retained
            .runs
            .first()
            .is_some_and(|run| run.lifecycle.is_terminal())
    };
    while !ended(&host.model) || controller.is_running() {
        assert!(Instant::now() < deadline, "the run never stopped");
        controller.update(&mut host, &export_io);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    let stopped_for = |model: &Model| {
        let shown = rows(model);
        assert!(
            shown.iter().all(|row| row.last_run != LastRun::Running),
            "no analysis of an ended run is running: {:?}",
            shown.iter().map(|row| &row.last_run).collect::<Vec<_>>()
        );
        let stopped = row(&shown, tran).last_run;
        let LastRun::Stopped(Some(seconds)) = stopped else {
            panic!("the transient reads stopped with its time: {stopped:?}");
        };
        assert!(seconds > 0.0, "{seconds}");
        assert_eq!(
            stopped.text(),
            format!(
                "stopped \u{b7} {}",
                crate::quantity::format_elapsed(seconds)
            )
        );
        seconds
    };
    // A machine that plotted the task before Stop reached it kept that already.
    host.model.simulation.retained.runs[0]
        .analyses
        .retain(|result| result.provenance.as_ref() != Some(&solving));
    let kept_nothing = stopped_for(&host.model);

    // Where outputs are drawn while they solve, the run keeps what it plotted
    // of the task Stop ended: the analysis is still stopped, for as long.
    host.model.simulation.retained.runs[0].analyses.push(
        crate::state::AnalysisResult::live_transient_partial(
            1,
            crate::state::AnalysisType::Transient,
            "TRAN",
        )
        .with_provenance(solving),
    );
    assert_eq!(stopped_for(&host.model), kept_nothing);
}

/// The Settings cell of `id`'s row as the table holds it: its words, and the
/// state at its right end with its mark.
fn settings_cell(rows: &[ListRow], id: AnalysisInstanceId) -> String {
    format!("{:?}", row_cells(&row(rows, id), false)[1])
}

/// An analysis whose form leaves out a field it cannot run without carries
/// the failure mark in Settings and says what it needs, as one that needs
/// another analysis does; choosing the field clears it. A steady state that
/// loses its tone says so on its own row.
#[test]
fn an_analysis_whose_form_is_incomplete_says_what_it_needs() {
    let mut harness = SimulateTestHost::harness();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    let (pss, _) = plan.insert(AnalysisKind::Pss).expect("PSS inserts");
    let set_tone = |tone: &str| {
        let tone = tone.to_owned();
        move |draft: &mut AnalysisDraft| {
            if let AnalysisDraft::Pss(draft) = draft {
                draft.tone_sources = tone;
            }
        }
    };
    plan.edit(pss, set_tone("VSRC"))
        .expect("the PSS names its tone");
    let (pstb, _) = plan.insert(AnalysisKind::Pstb).expect("PSTB inserts");
    plan.bind_dependency(pstb, AnalysisKind::Pss, pss)
        .expect("PSTB binds its PSS");
    let set_probe = |probe: &str| {
        let probe = probe.to_owned();
        move |draft: &mut AnalysisDraft| {
            if let AnalysisDraft::Pstb(draft) = draft {
                draft.probe_source = probe;
            }
        }
    };
    plan.edit(pstb, set_probe(""))
        .expect("the probe is cleared");

    let shown = rows(&harness.model);
    assert_eq!(row(&shown, pstb).problem.as_deref(), Some("needs a probe"));
    let cell = settings_cell(&shown, pstb);
    assert!(
        cell.contains(r#"text: "Needs a probe""#)
            && cell.contains("Problem(Failure)")
            && cell.contains("state: None"),
        "a row with no settings reads its reason in their place: {cell}"
    );

    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    plan.edit(pstb, set_probe("LP1"))
        .expect("the probe is chosen");
    assert_eq!(row(&rows(&harness.model), pstb).problem, None);

    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    plan.edit(pss, set_tone(""))
        .expect("the PSS loses its tone");
    assert_eq!(
        row(&rows(&harness.model), pss).problem.as_deref(),
        Some("needs a periodic tone source")
    );
}

/// A refused analysis's Settings cell carries the refusal and its mark in
/// place of the settings it would state; set right, the settings return.
#[test]
fn a_refused_row_reads_its_refusal_in_place_of_its_settings() {
    let mut harness = SimulateTestHost::harness();
    let set_stop = |stop: &str| {
        let stop = stop.to_owned();
        move |draft: &mut AnalysisDraft| {
            if let AnalysisDraft::Ac(draft) = draft {
                draft.fstart = "10k".to_owned();
                draft.fstop = stop;
                draft.points = "10".to_owned();
            }
        }
    };
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    let (ac, _) = plan.insert(AnalysisKind::Ac).expect("AC inserts");
    plan.edit(ac, set_stop("1k"))
        .expect("the AC takes its band");

    let shown = rows(&harness.model);
    let problem = row(&shown, ac)
        .problem
        .clone()
        .expect("a Stop below Start is refused on the row");
    // The row opens the sentence with a capital, as one standing alone does.
    let sentence = super::super::drafts::capitalised(&problem);
    let cell = settings_cell(&shown, ac);
    assert!(
        cell.contains(&format!("text: {sentence:?}"))
            && cell.contains("Problem(Failure)")
            && cell.contains("state: None"),
        "the cell reads the refusal with its mark: {cell}"
    );
    assert!(
        !cell.contains("/dec"),
        "the cell states no settings beside the refusal: {cell}"
    );

    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    plan.edit(ac, set_stop("100k"))
        .expect("the AC takes its band");
    let shown = rows(&harness.model);
    assert_eq!(row(&shown, ac).problem, None);
    assert!(
        settings_cell(&shown, ac).contains("/dec"),
        "an analysis that can run states its settings"
    );
}

/// Every kind with a field it cannot run without names that field on its
/// row when it is left empty, each kind added as the catalogue adds it and
/// bound to the analysis it uses. A refusal that names no such field reads
/// on the row exactly as the form says it.
#[test]
fn a_required_field_left_empty_is_named_on_the_row() {
    let mut harness = SimulateTestHost::harness();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    let (pss, _) = plan.insert(AnalysisKind::Pss).expect("PSS inserts");
    plan.edit(pss, |draft| {
        if let AnalysisDraft::Pss(draft) = draft {
            draft.tone_sources = "VSRC".to_owned();
        }
    })
    .expect("the PSS names its tone");
    let (tran, _) = plan
        .insert(AnalysisKind::Transient)
        .expect("a transient inserts");
    let mut add = |kind: AnalysisKind, clear: fn(&mut AnalysisDraft)| {
        let (id, _) = plan.insert(kind).expect("it inserts");
        if let [used] = kind.prerequisites() {
            let prerequisite = if *used == AnalysisKind::Pss {
                pss
            } else {
                tran
            };
            plan.bind_dependency(id, *used, prerequisite)
                .expect("it binds what it uses");
        }
        plan.edit(id, clear).expect("it takes the edit");
        id
    };
    let cases = [
        // The kinds that use another analysis come first, so the one each
        // binds is still the nearest of its family above it.
        (
            add(AnalysisKind::Pac, |draft| {
                if let AnalysisDraft::Pac(pac) = draft {
                    pac.input_source.clear();
                }
            }),
            "needs an input source",
        ),
        (
            add(AnalysisKind::Pnoise, |draft| {
                if let AnalysisDraft::Pnoise(pnoise) = draft {
                    pnoise.output_node.clear();
                }
            }),
            "needs an output node",
        ),
        (
            add(AnalysisKind::Pxf, |draft| {
                if let AnalysisDraft::Pxf(pxf) = draft {
                    pxf.input_source.clear();
                }
            }),
            "needs an input source",
        ),
        (
            add(AnalysisKind::Fourier, |draft| {
                if let AnalysisDraft::Fourier(fourier) = draft {
                    fourier.output_node.clear();
                }
            }),
            "needs an output node",
        ),
        (
            add(AnalysisKind::Transient, |draft| {
                if let AnalysisDraft::Transient(tran) = draft {
                    tran.stop.clear();
                }
            }),
            "needs a stop time",
        ),
        (
            add(AnalysisKind::DcSweep, |draft| {
                if let AnalysisDraft::DcSweep(dc) = draft {
                    dc.source.clear();
                }
            }),
            "needs something to sweep",
        ),
        (
            add(AnalysisKind::Noise, |draft| {
                if let AnalysisDraft::Noise(noise) = draft {
                    noise.output.clear();
                }
            }),
            "needs an output node or expression",
        ),
        (
            add(AnalysisKind::PoleZero, |draft| {
                if let AnalysisDraft::PoleZero(pz) = draft {
                    pz.input_pos.clear();
                }
            }),
            "needs an input node",
        ),
        (
            add(AnalysisKind::Sensitivity, |draft| {
                if let AnalysisDraft::Sensitivity(sens) = draft {
                    sens.output_expr.clear();
                }
            }),
            "needs an output expression",
        ),
        (
            add(AnalysisKind::Pss, |draft| {
                if let AnalysisDraft::Pss(pss) = draft {
                    pss.osc_mode = true;
                    pss.osc_node.clear();
                }
            }),
            "needs an oscillator node",
        ),
        (
            add(AnalysisKind::Stb, |draft| {
                if let AnalysisDraft::Stb(stb) = draft {
                    stb.probe_source.clear();
                }
            }),
            "needs a probe",
        ),
    ];
    let worded = add(AnalysisKind::Transient, |draft| {
        if let AnalysisDraft::Transient(tran) = draft {
            tran.step = "soon".to_owned();
        }
    });

    let shown = rows(&harness.model);
    for (id, needs) in cases {
        assert_eq!(row(&shown, id).problem.as_deref(), Some(needs), "{id:?}");
    }
    let setup = &harness.model.sim_setup;
    let draft = setup
        .stable_analysis_plan()
        .expect("stable plan")
        .instance(worded)
        .expect("the transient is held")
        .draft();
    let said = setup
        .analysis_draft_validation_error(draft)
        .expect("the form refuses a step it cannot read");
    assert_eq!(row(&shown, worded).problem, Some(said));
}

/// In a Monte Carlo run an analysis is scoped to points of the run set, as a
/// person chooses them, never to their trials: the chooser lists each point
/// once, saying the trials run there, Runs at counts points, and a choice of
/// one point runs every trial there.
#[test]
fn a_monte_carlo_run_is_scoped_to_points_not_to_their_trials() {
    use crate::simulation::controller::test_execution::pvt::run_set_divider;
    use rspice_simulation_contract::drafts::TranSetup;
    use rspice_simulation_contract::run_set::RunMode;

    let mut state = run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "100n".into(),
            step: "1n".into(),
            ..Default::default()
        }),
        &["27", "125"],
    );
    let run_set = &mut state.model.sim_setup.run_set;
    run_set.mode = RunMode::MonteCarlo;
    run_set.monte_carlo.trials = 40;
    let table = super::super::run_points::PointTable::of(run_set);
    assert!(table.rows.len() >= 2, "the fixture sweeps the temperature");
    assert!(
        table
            .rows
            .iter()
            .all(|row| row.trials.as_deref() == Some("40 trials")),
        "{:?}",
        table.rows
    );
    let points: Vec<String> = table.rows.iter().map(|row| row.key.clone()).collect();

    let tran = state
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .unwrap()
        .instances()
        .iter()
        .find(|instance| instance.kind() == AnalysisKind::Transient && instance.enabled())
        .expect("the fixture's transient")
        .id();
    let participation = participation::PlanParticipation::resolve(&state.model);
    assert_eq!(participation.space_keys, points);
    assert!(participation.point_keys.len() >= 40 * points.len());
    assert_eq!(
        row(&rows(&state.model), tran).runs_at,
        format!("All {}", points.len())
    );

    let one = points.last().cloned().expect("a point");
    state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .unwrap()
        .set_run_at(tran, AnalysisRunAt::SelectedPoints(vec![one.clone()]))
        .expect("the transient runs at one point");
    let participation = participation::PlanParticipation::resolve(&state.model);
    let entry = participation.for_instance(tran).expect("the transient");
    assert_eq!(entry.refusal, None);
    assert_eq!(entry.chosen, [one]);
    assert!(entry.keys.len() >= 40, "every trial at the point");
    assert_eq!(
        participation::run_at_value(entry, participation.space_keys.len()),
        format!("Chosen: 1 of {}", points.len())
    );
}

/// An AC that runs at times of a transient runs at those of the transient
/// pasted with it, wherever that stands, and keeps its own where the test has
/// it; pasted alone into another test, it asks for one.
#[test]
fn a_pasted_analysis_runs_at_the_transient_pasted_with_it() {
    use rspice_simulation_contract::small_signal_at::SmallSignalAt;

    let mut harness = SimulateTestHost::harness();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan");
    let (ac, _) = plan.insert(AnalysisKind::Ac).expect("AC inserts");
    let (transient, _) = plan
        .insert(AnalysisKind::Transient)
        .expect("transient inserts");
    plan.edit(ac, |draft| {
        *draft.small_signal_at_mut().expect("an AC reads a state") =
            SmallSignalAt::TransientTimes {
                transient: Some(transient),
                times: "1m".to_owned(),
            };
    })
    .expect("the AC runs at the transient");

    // What the last AC of the open test runs at, and its last transient.
    let read = |model: &Model| {
        let plan = model.sim_setup.stable_analysis_plan().expect("stable plan");
        let last = |kind| {
            plan.instances()
                .iter()
                .rev()
                .find(|instance| instance.kind() == kind)
                .expect("the analysis was pasted")
        };
        let (at, times) = last(AnalysisKind::Ac)
            .draft()
            .small_signal_at()
            .and_then(SmallSignalAt::transient_times)
            .expect("it runs at times");
        assert_eq!(times, "1m");
        (at, last(AnalysisKind::Transient).id())
    };

    clipboard::copy_analyses(&mut harness.cx(), &[ac]);
    let alone = harness.state.analysis_list.clipboard.clone();
    clipboard::paste_analyses(&mut harness.cx());
    assert_eq!(read(&harness.model).0, Some(transient), "the test has it");

    clipboard::copy_analyses(&mut harness.cx(), &[ac, transient]);
    clipboard::paste_analyses(&mut harness.cx());
    let (at, pasted) = read(&harness.model);
    assert_ne!(pasted, transient);
    assert_eq!(at, Some(pasted));

    harness.model.add_test("other").expect("a test is added");
    clipboard::paste_analyses(&mut harness.cx());
    let (at, pasted) = read(&harness.model);
    assert_eq!(at, Some(pasted), "both came into the other test");

    harness.state.analysis_list.clipboard = alone;
    clipboard::paste_analyses(&mut harness.cx());
    assert_eq!(read(&harness.model).0, None, "it came alone");
}
