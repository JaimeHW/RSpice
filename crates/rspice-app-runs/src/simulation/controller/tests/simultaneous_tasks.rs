//! A run's tasks solving together, and runs waiting behind a running one.
//!
//! Each run here is pressed and driven frame by frame through the real
//! controller and store, as the application does. The clocks read are the
//! ones the run publishes for its tables (`execution.started_tasks`).

use super::*;
use crate::state::StartedTask;
use rspice_app_state::workbench::preferences::ScalarPreference;
use rspice_simulation::execution::run_memory::{
    MachineMemory, forget_machine_memory_here, pretend_machine_memory_here, task_peak_bytes,
};
use std::time::{Duration, Instant};

/// Six tasks, the first by far the longest, its step held to a microsecond
/// for twenty thousand steps, so at a width above one the later ones finish
/// before it.
const UNEVEN: &str = "* tasks of uneven length\n\
    V1 in 0 DC 1 SIN(0 1 1k)\n\
    R1 in out 1k\n\
    C1 out 0 100n\n\
    R2 out 0 1k\n\
    .tran 1u 20m 0 1u\n\
    .op\n\
    .dc V1 0 1 0.05\n\
    .ac dec 20 1 1meg\n\
    .tran 1u 1m\n\
    .dc V1 0 2 0.1\n\
    .end\n";

/// Six long tasks, none needing another.
const LONG: &str = "* six long tasks\n\
    V1 in 0 DC 0 SIN(0 1 1k)\n\
    R1 in out 1k\n\
    C1 out 0 100n\n\
    R2 out 0 1k\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .tran 10u 200m\n\
    .end\n";

/// How long a run here may take before it is taken to have hung.
const LIMIT: Duration = Duration::from_secs(180);

/// The cores this machine solves on.
fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// A host holding `deck`, with Simultaneous tasks at `simultaneous` (0 is
/// Auto).
fn deck_host(deck: &str, simultaneous: u32) -> RunTestHost {
    let mut state = RunTestHost::default();
    state
        .model
        .preferences
        .set_scalar(ScalarPreference::SimultaneousTasks, simultaneous)
        .expect("the count is one the preference holds");
    state.model.simulation.execution.run_intent = SimulationRunIntent::ManualDeck;
    state
        .model
        .simulation
        .source
        .netlist_content
        .set(deck.to_owned());
    state
}

/// Press Run on the deck `state` holds, as the Run button does.
fn press_run(state: &mut RunTestHost, controller: &mut SimulationController) {
    controller
        .prepare_deck_run(&*state)
        .expect("the fixture deck prepares");
    state.model.simulation.execution.trigger_simulation = true;
}

/// Drive frames until `done` says so.
fn frames_until(
    state: &mut RunTestHost,
    controller: &mut SimulationController,
    mut done: impl FnMut(&RunTestHost, &SimulationController) -> bool,
) {
    let export_io = MockExportWorkflowIo::default();
    let deadline = Instant::now() + LIMIT;
    loop {
        controller.update(state, &export_io);
        if done(state, controller) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the run timed out: {}",
            state.model.simulation.execution.status
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Run the deck `state` holds to its end; how long it took.
fn run_to_end(state: &mut RunTestHost, controller: &mut SimulationController) -> Duration {
    let started = Instant::now();
    press_run(state, controller);
    frames_until(state, controller, |_, controller| {
        !controller.has_active_batch()
    });
    started.elapsed()
}

/// The tasks solving as the last frame ended.
fn solving(state: &RunTestHost) -> usize {
    state
        .model
        .simulation
        .execution
        .started_tasks
        .iter()
        .filter(|task| task.finished.is_none())
        .count()
}

/// The most tasks `record` says solved at once. A task's time runs from its
/// start up to, not including, its finish.
fn most_at_once(record: &[StartedTask]) -> usize {
    let mut edges = record
        .iter()
        .flat_map(|task| {
            let finished = task.finished.expect("every task of an ended run finished");
            [(task.started, 1_i32), (finished, -1)]
        })
        .collect::<Vec<_>>();
    edges.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut solving = 0_i32;
    let mut most = 0_i32;
    for (_, step) in edges {
        solving += step;
        most = most.max(solving);
    }
    usize::try_from(most).unwrap_or_default()
}

/// A line as it reads however fast the machine is: the words holding a
/// digit, and a unit of time after one, left out.
fn steady(message: &str) -> String {
    const TIME_UNITS: [&str; 6] = ["s", "ms", "µs", "us", "ns", "min"];
    let mut after_number = false;
    message
        .split_whitespace()
        .filter(|word| {
            let number = word.chars().any(|c| c.is_ascii_digit());
            let unit = after_number && TIME_UNITS.contains(&word.trim_end_matches([',', ';', ')']));
            after_number = number;
            !number && !unit
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the engine wrote `message` because time passed, as it states
/// where a long transient has got to every two seconds: a slower machine,
/// or one busy with other work, writes more of them.
fn paced(message: &str) -> bool {
    message.starts_with("Transient progress: ")
}

/// What a run left that a reader reads: its results, its run log and the
/// Console, in order, each line as it reads however fast the machine is.
#[derive(Debug, PartialEq)]
struct RunReading {
    lifecycle: SimulationRunLifecycle,
    results: Vec<String>,
    traces: Vec<(
        String,
        rspice_results::waveform::WaveformValues,
        rspice_results::waveform::WaveformValues,
    )>,
    run_log: Vec<String>,
    console: Vec<String>,
}

fn reading(state: &RunTestHost) -> RunReading {
    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 1, "{}", state.model.simulation.execution.status);
    let run = &runs[0];
    RunReading {
        lifecycle: run.lifecycle,
        results: run
            .analyses
            .iter()
            .map(|analysis| {
                format!(
                    "{} {:?} {} {:?} {:?} {:?}",
                    analysis.label,
                    analysis.analysis_type,
                    analysis.success,
                    analysis.error_message,
                    analysis.provenance,
                    analysis.dc_op,
                )
            })
            .collect(),
        traces: run
            .analyses
            .iter()
            .flat_map(|analysis| &analysis.waveforms)
            .map(|trace| (trace.name.clone(), trace.x.clone(), trace.y.clone()))
            .collect(),
        run_log: run
            .log
            .lines()
            .iter()
            .filter(|line| !paced(&line.message))
            .map(|line| format!("{:?} {}", line.source, steady(&line.message)))
            .collect(),
        console: state
            .model
            .log_buffer
            .entries()
            .filter(|entry| !paced(&entry.message))
            .map(|entry| {
                format!(
                    "{:?} {:?} {}",
                    entry.source,
                    entry.severity,
                    steady(&entry.message)
                )
            })
            .collect(),
    }
}

/// A run reads the same solved one task at a time and several at once:
/// results, run log and Console in declared order, though at a width above
/// one its later, shorter tasks finish before its first.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_reads_the_same_one_task_at_a_time_and_several_at_once() {
    crate::diagnostics::engine_log::studio_logger_for_tests();

    let mut one = deck_host(UNEVEN, 1);
    run_to_end(&mut one, &mut SimulationController::new());
    let one_record = one.model.simulation.execution.started_tasks.clone();
    assert_eq!(one_record.len(), 6, "every task started once");
    assert_eq!(most_at_once(&one_record), 1, "{one_record:?}");

    // Whether a frame found a later task finished while the first still
    // solved: one that started after the first and ended before it, so the
    // two solved at once. One task at a time, no later task starts until the
    // first has ended.
    let mut overtaken = false;
    let mut several = deck_host(UNEVEN, 0);
    let mut controller = SimulationController::new();
    press_run(&mut several, &mut controller);
    frames_until(&mut several, &mut controller, |state, controller| {
        if let Some((first, later)) = state.model.simulation.execution.started_tasks.split_first()
            && first.finished.is_none()
            && later.iter().any(|task| task.finished.is_some())
        {
            overtaken = true;
        }
        !controller.has_active_batch()
    });
    let record = several.model.simulation.execution.started_tasks.clone();
    assert_eq!(record.len(), 6, "every task started once");

    assert_eq!(reading(&one), reading(&several));
    let failures = several.model.simulation.retained.runs[0]
        .analyses
        .iter()
        .filter(|analysis| !analysis.success)
        .map(|analysis| (&analysis.label, &analysis.error_message))
        .collect::<Vec<_>>();
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(
        reading(&several).lifecycle,
        SimulationRunLifecycle::Completed
    );
    assert_eq!(
        record.iter().map(|task| task.instance).collect::<Vec<_>>(),
        one_record
            .iter()
            .map(|task| task.instance)
            .collect::<Vec<_>>(),
        "the record names the tasks in declared order at either width"
    );

    if cores() < 2 {
        return;
    }
    assert!(
        overtaken,
        "a later task finished while the first still solved, and its result still entered \
         after: {record:?}"
    );
}

/// The analysis that reads a transient's waveforms starts only once the
/// transient has finished; the analyses that need nothing solve beside it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_dependent_task_starts_after_its_parent_and_independent_ones_overlap_it() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_simulation_contract::fourier_draft::{FourierConfig, FourierDialogState};

    let mut state = super::super::prepared_run::fixtures::runnable_state();
    state.model.sim_setup.run_set =
        rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
    for id in plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>()
    {
        plan.set_enabled(id, false).unwrap();
    }
    let (parent, _) = plan.insert(AnalysisKind::Transient).unwrap();
    let (dependent, _) = plan.insert(AnalysisKind::Fourier).unwrap();
    let (operating_point, _) = plan.insert(AnalysisKind::OperatingPoint).unwrap();
    let (sweep, _) = plan.insert(AnalysisKind::DcSweep).unwrap();
    plan.edit(parent, |draft| {
        let AnalysisDraft::Transient(draft) = draft else {
            unreachable!()
        };
        draft.stop = "10m".into();
        draft.step = "1u".into();
        draft.start = "0".into();
        draft.max_step = "1u".into();
    })
    .unwrap();
    plan.edit(dependent, |draft| {
        *draft = AnalysisDraft::Fourier(FourierDialogState::from_config(&FourierConfig {
            fundamental_freq: 100.0,
            num_harmonics: 4,
            num_periods: 1,
            output_node: "out".into(),
            output_ref: "0".into(),
            additional_outputs: Vec::new(),
            start_time: 0.0,
            stop_time: 0.01,
            compute_thd: true,
            normalize: false,
        }));
    })
    .unwrap();
    plan.edit(sweep, |draft| {
        let AnalysisDraft::DcSweep(draft) = draft else {
            unreachable!()
        };
        // The divider's supply.
        draft.source = "VCC".into();
    })
    .unwrap();
    plan.bind_dependency(dependent, AnalysisKind::Transient, parent)
        .unwrap();
    state
        .model
        .preferences
        .set_scalar(ScalarPreference::SimultaneousTasks, 0)
        .unwrap();
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    assert!(!state.run_active_design_checks().unwrap().has_errors());

    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&state)
        .expect("prepare the plan");
    state.model.simulation.execution.trigger_simulation = true;
    frames_until(&mut state, &mut controller, |_, controller| {
        !controller.has_active_batch()
    });

    let run = &state.model.simulation.retained.runs[0];
    assert_eq!(
        run.lifecycle,
        SimulationRunLifecycle::Completed,
        "{:?}",
        run.analyses
            .iter()
            .map(|analysis| (&analysis.label, &analysis.error_message))
            .collect::<Vec<_>>()
    );
    let record = &state.model.simulation.execution.started_tasks;
    let clock_of = |authored: crate::product::AnalysisInstanceId| {
        let instance = run
            .analyses
            .iter()
            .filter_map(|analysis| analysis.provenance.as_ref())
            .find(|provenance| provenance.authored_source_instance_id() == authored)
            .expect("the analysis ran")
            .source_instance_id();
        record
            .iter()
            .find(|task| task.instance == instance)
            .expect("the task is in the run's record")
            .clone()
    };
    let parent = clock_of(parent);
    let dependent = clock_of(dependent);
    let parent_finished = parent.finished.expect("the transient finished");
    assert!(
        dependent.started >= parent_finished,
        "the Fourier analysis started at {} before the transient it reads finished at {parent_finished}",
        dependent.started
    );

    if cores() < 2 {
        return;
    }
    for independent in [clock_of(operating_point), clock_of(sweep)] {
        assert!(
            independent.started < parent_finished,
            "an analysis needing nothing waited for the transient: {record:?}"
        );
    }
}

/// When the memory free holds two of a run's tasks, no more than two solve
/// at once, and the run still finishes.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_whose_memory_holds_two_tasks_solves_at_most_two_at_once() {
    let mut state = deck_host(UNEVEN, 0);
    let mut controller = SimulationController::new();
    // The deck flattens to four devices.
    let task = task_peak_bytes(4);
    pretend_machine_memory_here(MachineMemory {
        installed_bytes: 64 << 30,
        free_bytes: 2 * task + task / 2,
    });
    let mut most_seen = 0;
    press_run(&mut state, &mut controller);
    frames_until(&mut state, &mut controller, |state, controller| {
        most_seen = most_seen.max(solving(state));
        !controller.has_active_batch()
    });
    forget_machine_memory_here();

    let record = &state.model.simulation.execution.started_tasks;
    assert_eq!(record.len(), 6, "every task ran");
    assert_eq!(
        state.model.simulation.retained.runs[0].lifecycle,
        SimulationRunLifecycle::Completed
    );
    assert!(most_seen <= 2, "{most_seen} tasks solved at once");
    assert!(most_at_once(record) <= 2, "{record:?}");
    if cores() >= 2 {
        assert_eq!(most_at_once(record), 2, "{record:?}");
    }
}

/// A result that waits for its turn is held in memory until then, so it
/// counts against the memory the run started with: behind a slow first task,
/// memory for three holds two more, solving or finished.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn finished_results_waiting_for_their_turn_count_against_the_memory() {
    let mut state = deck_host(UNEVEN, 0);
    let mut controller = SimulationController::new();
    let task = task_peak_bytes(4);
    pretend_machine_memory_here(MachineMemory {
        installed_bytes: 64 << 30,
        free_bytes: 3 * task + task / 2,
    });
    run_to_end(&mut state, &mut controller);
    forget_machine_memory_here();

    let record = &state.model.simulation.execution.started_tasks;
    assert_eq!(record.len(), 6, "every task ran");
    let first = record[0].finished.expect("the first task finished");
    let beside_it = record[1..]
        .iter()
        .filter(|task| task.started < first)
        .count();
    assert!(beside_it <= 2, "{beside_it} tasks were held: {record:?}");
}

/// The run `state` holds, checked to hold its tasks' results in the tasks'
/// order.
fn stopped_run(state: &RunTestHost) -> &crate::state::SimulationRun {
    let run = &state.model.simulation.retained.runs[0];
    run.prepared_receipt()
        .expect("the run was prepared")
        .validate_result_prefix(run.analyses.iter().map(|analysis| &analysis.data))
        .expect("the results are in the tasks' order");
    assert_eq!(run.lifecycle, SimulationRunLifecycle::Aborted);
    assert!(!run.success);
    assert_eq!(
        state
            .model
            .simulation
            .execution
            .ended
            .map(|ended| ended.run),
        Some(run.id),
        "the stopped run is the last to have ended"
    );
    run
}

/// Stop keeps every task that had finished, in the tasks' order: one stopped
/// before a finished one is noted in its place, and those after the last
/// finished one are left out.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stop_keeps_the_tasks_that_had_finished_in_their_order() {
    const MIXED: &str = "* quick tasks among endless ones
        V1 in 0 DC 1 SIN(0 1 1k)
        R1 in out 1k
        C1 out 0 100n
        R2 out 0 1k
        .tran 10u 20
        .op
        .dc V1 0 1 0.05
        .tran 10u 20
        .ac dec 20 1 1meg
        .tran 10u 20
        .end
";
    if cores() < 3 {
        use std::io::Write;
        writeln!(
            std::io::stderr(),
            "skipped: three tasks at once need three cores"
        )
        .expect("announce the missing core count");
        return;
    }
    let mut state = deck_host(MIXED, 3);
    let mut controller = SimulationController::new();
    press_run(&mut state, &mut controller);
    frames_until(&mut state, &mut controller, |state, _| {
        let record = &state.model.simulation.execution.started_tasks;
        record.len() == 6 && solving(state) == 3
    });
    state
        .model
        .simulation
        .request_abort_active_run()
        .expect("the run is stoppable");
    frames_until(&mut state, &mut controller, |_, controller| {
        !controller.has_active_batch()
    });

    let run = stopped_run(&state);
    let kept: Vec<_> = run
        .analyses
        .iter()
        .map(|analysis| (analysis.analysis_type, analysis.success))
        .collect();
    assert_eq!(
        kept,
        [
            (AnalysisType::Transient, false),
            (AnalysisType::DcOp, true),
            (AnalysisType::DcSweep, true),
            (AnalysisType::Transient, false),
            (AnalysisType::Ac, true),
        ]
    );
    assert_eq!(
        run.analyses[3].error_message.as_deref(),
        Some(rspice_results::analysis_result::STOPPED_BY_USER_MESSAGE)
    );
}

/// The tasks that had finished when Stop was pressed are kept in one update,
/// however many they are, as long as its budget lasts: the page is not held
/// for a frame by each. None of them is lost.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stop_keeps_every_finished_task_in_one_update() {
    use rspice_simulation::runner::TestTaskPool;

    const QUICK: usize = 24;
    let quick = ".op\n.ac dec 20 1 1meg\n".repeat(QUICK / 2);
    let deck = format!(
        "* quick tasks behind a held transient\n\
         V1 in 0 DC 1 AC 1 SIN(0 1 1k)\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .tran 1u 1m\n\
         {quick}.end\n"
    );
    // Start only the transient and hold its worker until Stop. Even a long
    // transient can finish before the other tasks on a busy machine.
    let first = TestTaskPool::new(1);
    let held = first.hold();
    let mut state = deck_host(&deck, 1);
    let mut controller = SimulationController::new();
    controller.solve_tasks_in(&first);
    controller.keeping_budget = LIMIT;
    press_run(&mut state, &mut controller);
    frames_until(&mut state, &mut controller, |state, _| solving(state) == 1);

    // The first task already has its worker. Let the rest take turns on
    // a second worker while the first stays held.
    controller.solve_tasks_in(&TestTaskPool::new(1));
    controller.pool.width = 2;
    frames_until(&mut state, &mut controller, |state, _| {
        let record = &state.model.simulation.execution.started_tasks;
        record.len() == QUICK + 1 && record[1..].iter().all(|task| task.finished.is_some())
    });
    assert!(
        controller.runner.is_running(),
        "the transient is still held"
    );
    state
        .model
        .simulation
        .request_abort_active_run()
        .expect("the run is stoppable");
    let export_io = MockExportWorkflowIo::default();
    // Deliver Stop before releasing the transient. Once it has stopped,
    // a single update must keep every finished task.
    controller.update(&mut state, &export_io);
    drop(held);
    crate::simulation::controller::test_execution::wait_until_settled(&controller);
    controller.update(&mut state, &export_io);
    assert!(!controller.has_active_batch(), "one update was enough");
    let run = stopped_run(&state);
    assert_eq!(run.analyses.len(), QUICK + 1);
    assert!(run.analyses[0].was_stopped());
    assert!(run.analyses[1..].iter().all(|analysis| analysis.success));
}

/// Stop pressed between a task's end and its result being kept, whether the
/// result has not been read or is being converted, keeps that result and
/// ends the run as stopped, because tasks were left. A run whose last task
/// had finished has nothing to stop and completes.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stop_after_a_task_finished_keeps_it_and_ends_the_run_as_stopped() {
    const THREE: &str = "* three quick tasks
        V1 in 0 DC 1 AC 1
        R1 in out 1k
        R2 out 0 1k
        .op
        .dc V1 0 1 0.05
        .ac dec 20 1 1meg
        .end
";
    const ONE: &str = "* one task
V1 in 0 DC 1
R1 in 0 1k
.op
.end
";
    let export_io = MockExportWorkflowIo::default();
    for (deck, converting) in [(THREE, false), (THREE, true), (ONE, false), (ONE, true)] {
        let deadline = Instant::now() + LIMIT;
        let (mut state, mut controller) = loop {
            let mut state = deck_host(deck, 1);
            let mut controller = SimulationController::new();
            press_run(&mut state, &mut controller);
            frames_until(&mut state, &mut controller, |_, controller| {
                controller.current_task_clock.is_some()
            });
            if controller.finishing.is_none() {
                crate::simulation::controller::test_execution::wait_until_finished_unpolled(
                    &controller.runner,
                );
                if converting {
                    controller.update(&mut state, &export_io);
                }
            }
            // On a busy machine a task this quick can end within the update
            // that starts it, which reads its result at once: the state with
            // the result still unread is then reached by another run.
            if converting || controller.finishing.is_none() {
                break (state, controller);
            }
            assert!(Instant::now() < deadline, "every result was read at once");
        };
        assert_eq!(controller.finishing.is_some(), converting);
        state
            .model
            .simulation
            .request_abort_active_run()
            .expect("the run is stoppable");
        frames_until(&mut state, &mut controller, |_, controller| {
            !controller.has_active_batch()
        });
        let run = if deck == THREE {
            stopped_run(&state)
        } else {
            let run = &state.model.simulation.retained.runs[0];
            assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed);
            run
        };
        assert_eq!(run.analyses.len(), 1);
        assert!(
            run.analyses[0].success,
            "{:?}",
            run.analyses[0].error_message
        );
    }
}

/// Stop ends every task solving, the followed one and those started before
/// their turn, and starts none of those still waiting.
#[cfg(not(target_arch = "wasm32"))]
#[test]
#[allow(clippy::print_stderr, reason = "the latency is the measurement")]
fn stop_ends_every_solving_task_and_starts_none_after_it() {
    // Two at once, so four wait when Stop is pressed.
    let mut state = deck_host(LONG, 2);
    let mut controller = SimulationController::new();
    let wanted = cores().min(2);
    press_run(&mut state, &mut controller);
    frames_until(&mut state, &mut controller, |state, _| {
        solving(state) >= wanted
    });

    let asked = Instant::now();
    let asked_unix = crate::time_compat::checked_unix_time_ms().unwrap() as f64 / 1000.0;
    state
        .model
        .simulation
        .request_abort_active_run()
        .expect("the run is stoppable");
    frames_until(&mut state, &mut controller, |_, controller| {
        !controller.has_active_batch()
    });
    let latency = asked.elapsed();
    eprintln!(
        "Stop with {wanted} tasks solving: every task ended {:.1} ms after it was asked",
        latency.as_secs_f64() * 1000.0
    );

    assert_eq!(
        state.model.simulation.retained.runs[0].lifecycle,
        SimulationRunLifecycle::Aborted
    );
    let record = &state.model.simulation.execution.started_tasks;
    assert!(record.len() >= wanted && record.len() < 6, "{record:?}");
    for task in record {
        assert!(task.finished.is_some(), "a task still solves: {record:?}");
        assert!(
            task.started <= asked_unix,
            "a task started after Stop: {record:?}"
        );
    }
    assert!(!controller.is_running());
}

/// A run's tasks share the threads of one pool with the tasks of every other
/// run in the process. A run let go of while it solves, as a closed window's
/// or a finished test's is, stops its tasks: on the same two threads the next
/// run, of more tasks than that, ends, and Stop ends the one after it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_let_go_of_frees_its_threads_and_the_next_ends_and_stops() {
    /// Six tasks no run here waits out.
    const ENDLESS: &str = "* six tasks far longer than a run here may take\n\
        V1 in 0 DC 0 SIN(0 1 1k)\n\
        R1 in out 1k\n\
        C1 out 0 100n\n\
        R2 out 0 1k\n\
        .tran 10u 20\n\
        .tran 10u 20\n\
        .tran 10u 20\n\
        .tran 10u 20\n\
        .tran 10u 20\n\
        .tran 10u 20\n\
        .end\n";
    let threads = rspice_simulation::runner::TestTaskPool::new(2);
    let wanted = cores().min(2);

    {
        let mut state = deck_host(ENDLESS, 6);
        let mut controller = SimulationController::new();
        controller.solve_tasks_in(&threads);
        press_run(&mut state, &mut controller);
        frames_until(&mut state, &mut controller, |state, _| {
            solving(state) >= wanted
        });
    }

    let mut state = deck_host(UNEVEN, 6);
    let mut controller = SimulationController::new();
    controller.solve_tasks_in(&threads);
    run_to_end(&mut state, &mut controller);
    assert_eq!(
        state.model.simulation.retained.runs[0].lifecycle,
        SimulationRunLifecycle::Completed
    );
    assert_eq!(
        state.model.simulation.execution.started_tasks.len(),
        6,
        "every task solved"
    );

    let mut state = deck_host(ENDLESS, 6);
    let mut controller = SimulationController::new();
    controller.solve_tasks_in(&threads);
    press_run(&mut state, &mut controller);
    frames_until(&mut state, &mut controller, |state, _| {
        solving(state) >= wanted
    });
    state
        .model
        .simulation
        .request_abort_active_run()
        .expect("the run is stoppable");
    frames_until(&mut state, &mut controller, |_, controller| {
        !controller.has_active_batch()
    });
    assert_eq!(
        state.model.simulation.retained.runs[0].lifecycle,
        SimulationRunLifecycle::Aborted
    );
    let record = &state.model.simulation.execution.started_tasks;
    assert!(
        record.iter().all(|task| task.finished.is_some()),
        "a task still solves: {record:?}"
    );
    assert!(!controller.is_running());
}

/// A Run pressed while a run goes waits behind it and starts once it has
/// ended; a waiting run removed before its turn never starts.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_second_run_waits_behind_the_first_and_a_removed_one_never_starts() {
    const SECOND: &str = "* second\nV1 in 0 DC 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n";
    const REMOVED: &str = "* removed\nV1 in 0 DC 1\nR1 in out 1k\nR2 out 0 3k\n.op\n.end\n";

    let mut state = deck_host(UNEVEN, 0);
    let mut controller = SimulationController::new();
    press_run(&mut state, &mut controller);
    frames_until(&mut state, &mut controller, |state, _| solving(state) >= 1);

    for deck in [SECOND, REMOVED] {
        state
            .model
            .simulation
            .source
            .netlist_content
            .set(deck.to_owned());
        press_run(&mut state, &mut controller);
        frames_until(&mut state, &mut controller, |_, _| true);
    }
    let queued = state.model.simulation.execution.queued_runs.clone();
    assert_eq!(queued.len(), 2, "both presses wait: {queued:?}");
    assert_eq!(state.model.simulation.retained.runs.len(), 1);
    state.model.simulation.execution.cancel_queued_run = Some(queued[1].ticket);

    // The first run, by the order runs are numbered in.
    let first = |state: &RunTestHost| {
        state
            .model
            .simulation
            .retained
            .runs
            .iter()
            .min_by_key(|run| run.id)
            .expect("the first run is kept")
            .lifecycle
    };
    let mut first_ended_before_second = true;
    frames_until(&mut state, &mut controller, |state, controller| {
        if state.model.simulation.retained.runs.len() > 1
            && first(state) != SimulationRunLifecycle::Completed
        {
            first_ended_before_second = false;
        }
        !controller.has_active_batch()
    });

    assert!(first_ended_before_second);
    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 2, "the removed run never started");
    assert!(
        runs.iter()
            .all(|run| run.lifecycle == SimulationRunLifecycle::Completed),
        "{:?}",
        runs.iter().map(|run| run.lifecycle).collect::<Vec<_>>()
    );
    let second = runs
        .iter()
        .max_by_key(|run| run.id)
        .expect("the second run");
    assert_eq!(
        second.analyses.len(),
        1,
        "the second run ran the deck it was pressed on"
    );
    assert!(state.model.simulation.execution.queued_runs.is_empty());
    let console = state
        .model
        .log_buffer
        .entries()
        .map(|entry| entry.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        console
            .iter()
            .filter(|line| line.ends_with("waits for the running run to end, then runs"))
            .count(),
        2,
        "{console:?}"
    );
    assert!(
        console
            .iter()
            .any(|line| line.ends_with("was removed before it ran")),
        "{console:?}"
    );
}

/// The wall time of a 90-task corner plan, two supplies by 45 temperatures,
/// one task at a time and at Auto on this machine. Measured, not asserted:
/// `cargo test -p rspice-app-runs -- --ignored --nocapture ninety`.
#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "a measurement, run by hand"]
#[allow(clippy::print_stderr, reason = "the times are the measurement")]
fn ninety_task_corner_plan_wall_time() {
    use super::super::test_execution::pvt::run_set_divider;
    use crate::simulation::plan::AnalysisDraft;

    let temperatures = (0..45)
        .map(|index| format!("{}", -40 + index * 4))
        .collect::<Vec<_>>();
    let temperatures = temperatures.iter().map(String::as_str).collect::<Vec<_>>();
    let mut draft = AnalysisDraft::for_kind(AnalysisKind::Transient);
    if let AnalysisDraft::Transient(transient) = &mut draft {
        transient.stop = "1m".into();
        transient.step = "1u".into();
        transient.max_step = "1u".into();
    }
    let mut times = Vec::new();
    for simultaneous in [1, 0] {
        let mut state = run_set_divider(draft.clone(), &temperatures);
        state
            .model
            .preferences
            .set_scalar(ScalarPreference::SimultaneousTasks, simultaneous)
            .unwrap();
        state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
        state.sync_active_schematic_to_workspace();
        let mut controller = SimulationController::new();
        controller
            .preflight_run_set(&state)
            .expect("prepare the corner plan");
        let started = Instant::now();
        state.model.simulation.execution.trigger_simulation = true;
        frames_until(&mut state, &mut controller, |_, controller| {
            !controller.has_active_batch()
        });
        let wall = started.elapsed();
        let run = &state.model.simulation.retained.runs[0];
        assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed);
        let record = &state.model.simulation.execution.started_tasks;
        times.push((simultaneous, wall, record.len(), most_at_once(record)));
    }
    for (simultaneous, wall, tasks, most) in times {
        eprintln!(
            "90-task corner plan, Simultaneous tasks {}: {tasks} tasks in {:.2} s, at most {most} at once ({} cores)",
            if simultaneous == 0 {
                "Auto".to_owned()
            } else {
                simultaneous.to_string()
            },
            wall.as_secs_f64(),
            cores()
        );
    }
}
