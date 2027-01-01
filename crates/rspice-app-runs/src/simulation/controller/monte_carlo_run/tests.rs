//! A Monte Carlo run through the real controller, store and engine: its
//! nominal point first, then its trials, in one run that stops once its
//! yield is known.

use std::time::{Duration, Instant};

use super::*;
use crate::simulation::controller::SimulationRunIntent;
use crate::simulation::controller::test_execution::{MockExportWorkflowIo, pvt};
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use crate::state::{
    DesignVariableQuantity, SavedOutputCompatibility, SimulationRun, SimulationRunLifecycle,
};
use rspice_results::saved_output::SavedOutputMaterializationStatus;
use rspice_results::specification::{SpecEntry, SpecificationComparison, SpecificationDefinition};
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::run_set::{
    SamplingMethod, StatisticalDistribution, StatisticalParameter, Variation, VariesIn,
};
use rspice_simulation_contract::saved_output::SavedOutput;

mod corners;

/// The divider from 1 V with R2 at `{RB}` (1 kohm), one short transient,
/// an output reading the peak of V(out) as one number, limited to at least
/// 0.3 V, a 90 % yield gate, and a
/// Monte Carlo run of 100 trials varying RB by 10 % that stops once the
/// yield is known. Nominal V(out) is 0.5 V; 0.3 V is RB more than five
/// sigma low, so every trial passes.
fn divider_trials() -> RunTestHost {
    let mut state = pvt::divider();
    for component in &mut state.model.schematic.document_mut_for_test().components {
        match component.name.as_str() {
            "VDD" => "dc=1".clone_into(&mut component.params),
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
    let (analysis, _) = plan.insert(AnalysisKind::Transient).expect("a transient");
    plan.edit(analysis, |draft| {
        let AnalysisDraft::Transient(setup) = draft else {
            unreachable!("a transient's draft")
        };
        "1u".clone_into(&mut setup.stop);
        "100n".clone_into(&mut setup.step);
        "100n".clone_into(&mut setup.max_step);
    })
    .expect("its settings");
    let plan = plan.id();
    let content = &mut state.model.workspace.content;
    let variable = DesignVariable::new(
        "RB",
        "1k",
        DesignVariableQuantity::Resistance,
        "",
        None,
        true,
    )
    .expect("a well-formed variable");
    content
        .add_design_variable(plan, variable)
        .expect("the store takes the variable");
    let output = SavedOutput::new(
        "vout",
        "max(V(out))",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a well-formed output")
    .with_save(false);
    let output_id = output.id;
    content
        .add_saved_output(plan, output)
        .expect("the store takes the output");
    let mut definition = SpecificationDefinition::new_from_projection(&SpecEntry {
        measurement: "vout".to_owned(),
        expression: String::new(),
        min: Some(0.3),
        max: None,
        unit: "V".to_owned(),
        scope: Default::default(),
    });
    definition.output = Some(output_id);
    let payload = content.ensure_active_plan_data(plan);
    payload.specs.push(definition.projected_entry());
    payload.specification_definitions.push(definition);
    payload.specification_policy.monte_carlo =
        MonteCarloSpecificationGate::YieldAtLeast { percent: 90.0 };
    let run_set = &mut state.model.sim_setup.run_set;
    run_set.mode = RunMode::MonteCarlo;
    run_set.monte_carlo = MonteCarloSetup {
        trials: 100,
        stop_when_known: true,
        confidence_pct: 95.0,
        parameters: vec![StatisticalParameter {
            id: "statistic-001".into(),
            parameter: "RB".into(),
            model: None,
            file: String::new(),
            distribution: StatisticalDistribution::Gaussian,
            sigma: 10.0,
            percent: true,
            varies_in: VariesIn::Process,
        }],
        ..MonteCarloSetup::default()
    };
    state
}

/// Press Run and step the controller until the run ends.
fn run(state: &mut RunTestHost) {
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    let export_io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(state)
        .expect("the Monte Carlo run prepares");
    state.model.simulation.execution.trigger_simulation = true;
    controller.update(state, &export_io);
    let deadline = Instant::now() + Duration::from_secs(600);
    while controller.has_active_batch() {
        assert!(
            Instant::now() < deadline,
            "{}",
            state.model.simulation.execution.status
        );
        std::thread::sleep(Duration::from_millis(1));
        controller.update(state, &export_io);
    }
}

/// Check and prepare the run set, then press Run.
fn press(controller: &mut SimulationController, state: &mut RunTestHost) {
    controller
        .preflight_run_set(state)
        .expect("the Monte Carlo run prepares");
    state.model.simulation.execution.trigger_simulation = true;
    controller.update(state, &MockExportWorkflowIo::default());
}

/// Each member of `run` in order: its trial (`None` for the nominal point),
/// whether it is the run's reference point, and V(out) there.
fn members(run: &SimulationRun) -> Vec<(Option<u64>, bool, f64)> {
    run.analyses
        .iter()
        .map(|analysis| {
            let point = analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .unwrap_or_else(|| {
                    panic!(
                        "{} is not attributed to a point: {:?}\n{:#?}",
                        analysis.label,
                        analysis.error_message,
                        run.log
                            .lines()
                            .iter()
                            .map(|line| &line.message)
                            .collect::<Vec<_>>()
                    )
                });
            let value = analysis
                .saved_output_receipts
                .iter()
                .find_map(|receipt| match &receipt.status {
                    SavedOutputMaterializationStatus::Evaluated { value } => Some(value.value()),
                    _ => None,
                })
                .unwrap_or_else(|| {
                    panic!(
                        "vout read at {}: {:?}\n{:#?}",
                        analysis.label,
                        analysis.saved_output_receipts,
                        run.log
                            .lines()
                            .iter()
                            .map(|line| &line.message)
                            .collect::<Vec<_>>()
                    )
                });
            (trial_of(Some(point)), point.is_nominal(), value)
        })
        .collect()
}

/// A Monte Carlo with nothing to vary is warned of before it runs, with the
/// way to the page where its parameters are added; one that varies a
/// parameter is not.
#[test]
fn a_monte_carlo_with_nothing_to_vary_is_warned_of() {
    use crate::workbench::preflight::prepared_advisory;
    let warned = |state: &RunTestHost| {
        SimulationController::new()
            .preflight_run_set(state)
            .expect("the Monte Carlo run prepares")
            .advisories
            .into_iter()
            .map(prepared_advisory)
            .filter(|advisory| advisory.message.starts_with("Nothing varies"))
            .collect::<Vec<_>>()
    };
    let mut state = divider_trials();
    assert!(warned(&state).is_empty());
    state.model.sim_setup.run_set.monte_carlo.parameters.clear();
    let found = warned(&state);
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].remediation,
        Some(crate::state::PreflightRemediation::RunSet {
            dimension: None,
            mode: RunMode::MonteCarlo,
        })
    );
}

#[test]
fn monte_carlo_runs_nominal_first_then_stops_once_the_yield_is_known() {
    let mut state = divider_trials();
    run(&mut state);
    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 1, "{}", state.model.simulation.execution.status);
    let kept = members(&runs[0]);

    // The nominal point runs first and is the run's reference member.
    let (trial, nominal, value) = kept[0];
    assert_eq!((trial, nominal), (None, true));
    assert!((value - 0.5).abs() < 1e-9, "nominal V(out) {value}");

    // Then the trials, in order, none of them the reference, each its own
    // draw of RB.
    let trials: Vec<u64> = kept[1..].iter().map(|member| member.0.unwrap()).collect();
    assert_eq!(trials, (1..=trials.len() as u64).collect::<Vec<_>>());
    assert!(kept[1..].iter().all(|member| !member.1));
    let values: Vec<f64> = kept[1..].iter().map(|member| member.2).collect();
    assert!(
        values.windows(2).all(|pair| pair[0] != pair[1]),
        "{values:?}"
    );

    // Every trial passes, so a 90 % yield is known at 95 % confidence once
    // (1 - 0.9^(n+1)) / ((n+1) 0.1 0.9^n) reaches 40: after 51 trials, and
    // not one before.
    assert_eq!(trials.len(), 51);
    let lines = runs[0]
        .log
        .lines()
        .iter()
        .map(|line| line.message.clone())
        .collect::<Vec<_>>();
    assert!(
        lines.iter().any(|line| line
            == "Monte Carlo stopped after 51 of 100 trials: each specification's yield is \
                known, at 95 % confidence, to lie above or below 90 %."),
        "{lines:#?}"
    );

    // The same seed draws the same trials again.
    let mut again = divider_trials();
    run(&mut again);
    let replayed = members(&again.model.simulation.retained.runs[0]);
    assert_eq!(replayed, kept);
}

/// With no yield asked for there is nothing for a yield to be known against:
/// the run goes through all of its trials, those that fail among them, and
/// says why it does not stop.
#[test]
fn monte_carlo_with_no_yield_target_runs_every_trial() {
    let mut state = divider_trials();
    state.model.sim_setup.run_set.monte_carlo.trials = 6;
    let plan = state.model.sim_setup.analysis_plan.as_ref();
    let plan = plan.expect("a plan").id();
    let payload = state.model.workspace.content.ensure_active_plan_data(plan);
    payload.specification_policy.monte_carlo = MonteCarloSpecificationGate::NotGated;
    // No trial puts out 0.9 V: each of them fails.
    payload.specification_definitions[0].comparison =
        SpecificationComparison::Minimum { limit: 0.9 };
    payload.specs = vec![payload.specification_definitions[0].projected_entry()];
    run(&mut state);
    let kept = &state.model.simulation.retained.runs[0];
    let lines = log_of(kept);
    let trials: Vec<_> = members(kept).iter().filter_map(|member| member.0).collect();
    assert_eq!(trials, (1..=6).collect::<Vec<_>>(), "{lines:#?}");
    let said = lines
        .iter()
        .filter(|line| line.starts_with("Monte Carlo runs every trial: the test sets no yield"))
        .count();
    assert_eq!(said, 1, "{lines:#?}");
}

/// With "Save each trial's parameters" on, the run's log keeps what each
/// trial drew; with it off, it keeps nothing of the kind.
#[test]
fn monte_carlo_keeps_each_trial_s_parameters_where_asked() {
    // The engine writes the draws through the process logger, as in the app.
    crate::diagnostics::engine_log::studio_logger_for_tests();
    for keep in [false, true] {
        let mut state = divider_trials();
        let setup = &mut state.model.sim_setup.run_set.monte_carlo;
        setup.trials = 3;
        setup.stop_when_known = false;
        setup.save_parameters = keep;
        run(&mut state);
        let all = state.model.simulation.retained.runs[0]
            .log
            .lines()
            .iter()
            .map(|line| line.message.clone())
            .collect::<Vec<_>>();
        let drew = all
            .iter()
            .filter(|line| line.contains(" drew "))
            .cloned()
            .collect::<Vec<_>>();
        if keep {
            assert_eq!(drew.len(), 3, "{all:#?}");
            for (trial, line) in (1..=3).zip(&drew) {
                assert!(
                    line.starts_with(&format!("Trial {trial} drew RB ")),
                    "{line}"
                );
            }
        } else {
            assert!(drew.is_empty(), "{drew:#?}");
        }
    }
}

/// Each trial's analysis keeps what the trial drew, the value its circuit
/// solved with, and the run's trials share one table of what they vary; the
/// nominal point draws nothing.
#[test]
fn monte_carlo_keeps_what_each_trial_drew_with_its_analysis() {
    let mut state = divider_trials();
    let setup = &mut state.model.sim_setup.run_set.monte_carlo;
    setup.trials = 4;
    setup.stop_when_known = false;
    run(&mut state);
    let run = &state.model.simulation.retained.runs[0];
    let kept = members(run);
    assert_eq!(kept.len(), 5);
    assert!(run.analyses[0].monte_carlo_draws.is_none());
    let first = run.analyses[1]
        .monte_carlo_draws
        .as_ref()
        .expect("trial 1 keeps what it drew");
    let quantity = &first.quantities()[0];
    assert!(
        quantity.parameter.eq_ignore_ascii_case("RB"),
        "{quantity:?}"
    );
    assert_eq!(
        (quantity.kind, quantity.distribution),
        (
            rspice_results::monte_carlo_draws::VariationKind::Process,
            rspice_results::monte_carlo_draws::DrawDistribution::Gaussian
        )
    );
    for (analysis, (trial, _, out)) in run.analyses.iter().zip(&kept).skip(1) {
        let draws = analysis.monte_carlo_draws.as_ref().unwrap();
        assert!(draws.shares_quantities(first));
        let trial = trial.expect("a trial") as usize;
        assert_eq!(draws.trials(), [trial - 1]);
        let rb = draws.value(0, 0).expect("RB drawn");
        let expected = rb / (1.0e3 + rb);
        // The record keeps the draw to f32's seven digits.
        assert!(
            (out - expected).abs() < 1e-6,
            "trial {trial}: {out} from RB {rb}"
        );
    }
}

/// The divider's campaign keeping its trials for resume, its engine work
/// on `slots` solver workers, writing each trial's draw into the run's log
/// so the log shows which trials the engine solved.
fn kept_campaign_on(slots: u32) -> RunTestHost {
    crate::diagnostics::engine_log::studio_logger_for_tests();
    let mut state = divider_trials();
    let setup = &mut state.model.sim_setup.run_set.monte_carlo;
    setup.retain_trials = true;
    setup.save_parameters = true;
    state
        .model
        .preferences
        .set_scalar(
            rspice_app_state::workbench::preferences::ScalarPreference::LocalParallelSlots,
            slots,
        )
        .expect("a worker count");
    state
}

/// Raise the plan's yield gate to `percent`, which leaves the campaign as
/// it was.
fn gate_at(state: &mut RunTestHost, percent: f64) {
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .expect("a plan")
        .id();
    state
        .model
        .workspace
        .content
        .ensure_active_plan_data(plan)
        .specification_policy
        .monte_carlo = MonteCarloSpecificationGate::YieldAtLeast { percent };
}

/// The trials the engine solved in `run`, by the draws its log kept.
fn solved(run: &SimulationRun) -> Vec<u64> {
    run.log
        .lines()
        .iter()
        .filter_map(|line| {
            let rest = line.message.strip_prefix("Trial ")?;
            let (number, _) = rest.split_once(" drew ")?;
            number.parse().ok()
        })
        .collect()
}

fn log_of(run: &SimulationRun) -> Vec<String> {
    run.log
        .lines()
        .iter()
        .map(|line| line.message.clone())
        .collect()
}

/// A run that stopped at trial 51 and is run again adopts trials 1 to 51
/// and its nominal point, solves only the trials after them, and counts
/// the adopted trials toward the yield it stops on; its members are those
/// of one run straight through, at one solver worker and at four.
#[test]
fn monte_carlo_resumes_a_kept_campaign_and_solves_only_the_rest() {
    let mut straight = divider_trials();
    gate_at(&mut straight, 94.0);
    run(&mut straight);
    let whole = members(&straight.model.simulation.retained.runs[0]);
    // A 94 % yield of trials that all pass is known once
    // (1 - 0.94^(n+1)) / ((n+1) 0.06 0.94^n) reaches 40: after 87 trials.
    assert_eq!(whole.len(), 88, "the nominal point and 87 trials");

    for slots in [1, 4] {
        let mut state = kept_campaign_on(slots);
        run(&mut state);
        let first = &state.model.simulation.retained.runs[0];
        assert_eq!(solved(first), (1..=51).collect::<Vec<_>>());
        assert!(
            first
                .facts
                .as_ref()
                .and_then(|facts| facts.monte_carlo.as_ref())
                .is_some_and(|campaign| campaign.seed == 12345),
            "the run keeps its campaign"
        );

        gate_at(&mut state, 94.0);
        run(&mut state);
        let resumed = &state.model.simulation.retained.runs[0];
        let lines = log_of(resumed);
        assert!(
            lines.iter().any(|line| line
                == "Monte Carlo resumed at trial 52 of 100: the 51 trials Run 1 kept for this \
                    campaign are adopted, not solved again."),
            "{lines:#?}"
        );
        assert_eq!(
            solved(resumed),
            (52..=87).collect::<Vec<_>>(),
            "{slots} workers"
        );
        assert!(
            lines.iter().any(|line| line
                == "Monte Carlo stopped after 87 of 100 trials: each specification's yield is \
                    known, at 95 % confidence, to lie above or below 94 %."),
            "{lines:#?}"
        );
        assert_eq!(members(resumed), whole, "{slots} workers");
        assert_saves(&state);
    }
}

/// The project's runs read back as a save writes them: an adopted trial is
/// the result of its own run's task, not of the run that kept it.
fn assert_saves(state: &RunTestHost) {
    assert_eq!(
        crate::io::capture_simulation_results(&state.model.simulation).validate(),
        Ok(()),
        "every run's record holds"
    );
}

/// The one analysis that the divider's test runs.
fn analysis(state: &RunTestHost) -> rspice_vocabulary::product::AnalysisInstanceId {
    let plan = state.model.sim_setup.analysis_plan.as_ref();
    let mut runs = plan.expect("a plan").instances().iter();
    runs.find(|instance| instance.enabled())
        .expect("an analysis that runs")
        .id()
}

/// Drive the divider from the table in the file at `table`.
fn play(state: &mut RunTestHost, table: &std::path::Path) {
    let components = &mut state.model.schematic.document_mut_for_test().components;
    let drive = components
        .iter_mut()
        .find(|component| component.name == "VDD")
        .expect("the divider's drive");
    drive.kind = rspice_design::schematic::component_type::ComponentType::VoltageSourcePwlFile;
    drive.value = table.display().to_string().replace('\\', "/");
    drive.params.clear();
}

/// Anything a trial is drawn from or solved over, changed, makes another
/// campaign: the next run adopts nothing, solves every trial, and says it
/// starts afresh and why.
#[test]
fn monte_carlo_starts_afresh_when_its_campaign_changes() {
    use rspice_simulation_contract::numeric_override::{
        AnalysisNumericOverride, NumericOverrideOption, SolverOwnership,
    };
    type Change = (fn(&mut RunTestHost, &std::path::Path), &'static str);
    let changes: [Change; 5] = [
        (
            |state, _| state.model.sim_setup.run_set.monte_carlo.seed = 54321,
            "their seed is 12345 where this run's is 54321",
        ),
        (
            |state, _| state.model.sim_setup.run_set.monte_carlo.parameters[0].sigma = 5.0,
            "their statistical parameters differ from this run's",
        ),
        (
            |state, _| {
                let analysis = analysis(state);
                let plan = state.model.sim_setup.analysis_plan.as_mut();
                plan.expect("a plan")
                    .edit(analysis, |draft| {
                        let AnalysisDraft::Transient(setup) = draft else {
                            unreachable!("a transient's draft")
                        };
                        "50n".clone_into(&mut setup.max_step);
                    })
                    .expect("a shorter step");
            },
            "the settings of their analyses differ from this run's",
        ),
        (
            |state, _| {
                let analysis = analysis(state);
                let mut record = AnalysisNumericOverride::default();
                record
                    .set_for_instance(
                        AnalysisKind::Transient,
                        SolverOwnership::NONE,
                        NumericOverrideOption::Reltol,
                        "1e-6",
                    )
                    .expect("a tolerance");
                let plan = state.model.sim_setup.analysis_plan.as_mut();
                plan.expect("a plan")
                    .set_numeric_override(analysis, Some(record))
                    .expect("a tighter tolerance");
            },
            "the settings of their analyses differ from this run's",
        ),
        (
            |_, table| std::fs::write(table, "0 1\n1e-6 0.5\n").expect("the table is written"),
            "a data file or a Verilog-A module that they read has changed",
        ),
    ];
    let folder = std::env::temp_dir().join(format!(
        "rspice-campaign-table-{}-{}",
        std::process::id(),
        crate::product::RunId::new()
    ));
    std::fs::create_dir_all(&folder).expect("a folder of this test's own");
    let table = folder.join("drive.csv");
    for (change, differs) in changes {
        std::fs::write(&table, "0 1\n1e-6 1\n").expect("the table is written");
        let mut state = kept_through(4);
        play(&mut state, &table);
        run(&mut state);
        change(&mut state, &table);
        run(&mut state);
        let again = &state.model.simulation.retained.runs[0];
        let lines = log_of(again);
        assert_eq!(solved(again), vec![1, 2, 3, 4], "{differs}: {lines:#?}");
        assert!(
            lines.contains(&format!(
                "Monte Carlo starts afresh, because the trials that Run 1 kept were drawn for \
                 another campaign: {differs}."
            )),
            "{lines:#?}"
        );
    }
    let _ = std::fs::remove_dir_all(&folder);
}

/// A Latin hypercube cuts each range into as many parts as there are trials,
/// so more trials are another set of draws: each is solved, and the run holds
/// what a run straight through does.
#[test]
fn more_trials_of_a_latin_hypercube_are_drawn_afresh() {
    let hypercube = |trials| {
        let mut state = kept_through(trials);
        state.model.sim_setup.run_set.monte_carlo.method = SamplingMethod::LatinHypercube;
        state
    };
    let mut straight = hypercube(6);
    run(&mut straight);
    let mut state = hypercube(4);
    run(&mut state);
    state.model.sim_setup.run_set.monte_carlo.trials = 6;
    run(&mut state);
    let again = &state.model.simulation.retained.runs[0];
    assert_eq!(solved(again), (1..=6).collect::<Vec<_>>());
    let lines = log_of(again);
    assert!(
        lines.iter().any(|line| line.contains(
            "their sampling spreads its draws over 4 trials where this run's spreads them over 6."
        )),
        "{lines:#?}"
    );
    assert_eq!(
        members(again),
        members(&straight.model.simulation.retained.runs[0])
    );
}

/// The divider's campaign keeping its trials for resume, run straight
/// through `trials` trials.
fn kept_through(trials: u32) -> RunTestHost {
    let mut state = kept_campaign_on(1);
    let setup = &mut state.model.sim_setup.run_set.monte_carlo;
    setup.trials = trials;
    setup.stop_when_known = false;
    state
}

/// A campaign run again with every trial kept has nothing to solve: the run
/// takes the trials over, ends at once as a completed run and leaves nothing
/// that holds the next run back or waits for a Stop.
#[test]
fn a_campaign_kept_whole_ends_as_soon_as_it_is_run_again() {
    let mut state = kept_through(5);
    run(&mut state);
    let whole = members(&state.model.simulation.retained.runs[0]);
    assert_eq!(whole.len(), 6, "the nominal point and 5 trials");

    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    let mut controller = SimulationController::new();
    press(&mut controller, &mut state);
    assert!(
        !controller.has_active_batch(),
        "nothing is left to wait for"
    );
    let again = &state.model.simulation.retained.runs[0];
    assert!(again.success && again.lifecycle.is_terminal());
    let lines = log_of(again);
    assert!(
        lines.iter().any(|line| line
            == "Monte Carlo solves no trial again: Run 1 kept all 5 of this campaign's trials."),
        "{lines:#?}"
    );
    assert_eq!(solved(again), Vec::<u64>::new());
    assert_eq!(members(again), whole);
    assert_eq!(state.model.simulation.execution.status, "Complete");
    assert_saves(&state);
}

/// Trials one project kept, exported and imported into another, are adopted
/// by that project's next run of the campaign as its own kept trials are:
/// it resumes where the exporting run stopped, and its trials hold the
/// values of one run straight through.
#[test]
fn monte_carlo_resumes_trials_another_project_kept() {
    let mut straight = kept_through(10);
    run(&mut straight);
    let whole = members(&straight.model.simulation.retained.runs[0]);

    let mut exporting = kept_through(6);
    run(&mut exporting);
    let file = crate::simulation::kept_trials::export(&exporting.model.simulation.retained.runs[0])
        .expect("a run that kept its trials exports them");

    let mut importing = kept_through(10);
    let said = crate::simulation::kept_trials::import(
        &mut importing.model,
        "divider.rspice-trials",
        &file,
    )
    .expect("trials of the plan's campaign import");
    assert_eq!(
        said,
        "Imported 6 kept trials from divider.rspice-trials as Run 1; the next run of this \
         campaign adopts them rather than solving them again."
    );
    assert_saves(&importing);

    run(&mut importing);
    let resumed = &importing.model.simulation.retained.runs[0];
    let lines = log_of(resumed);
    assert!(
        lines.iter().any(|line| line
            == "Monte Carlo resumed at trial 7 of 10: the 6 trials Run 1 kept for this \
                campaign are adopted, not solved again."),
        "{lines:#?}"
    );
    assert_eq!(solved(resumed), vec![7, 8, 9, 10], "{lines:#?}");
    assert_eq!(members(resumed), whole);
    // The adopted trials answer this project's outputs, as the solved ones
    // do, so its limits judge every trial.
    let outputs = resumed
        .analyses
        .iter()
        .map(|analysis| {
            analysis
                .saved_output_receipts
                .iter()
                .map(|receipt| receipt.output_id)
                .collect::<Vec<_>>()
        })
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    assert_saves(&importing);
}

/// Trials of another campaign are refused, with a sentence naming the part
/// that differs, and the run history is left as it was.
#[test]
fn kept_trials_of_another_campaign_are_refused_naming_what_differs() {
    let mut exporting = kept_through(2);
    run(&mut exporting);
    let file = crate::simulation::kept_trials::export(&exporting.model.simulation.retained.runs[0])
        .expect("a run that kept its trials exports them");
    let refused = "These trials were drawn for another campaign, so a run of this plan cannot \
                   adopt them: ";
    // A change to the plan's campaign, and the part the refusal names.
    type Change = (fn(&mut MonteCarloSetup), &'static str);
    let changes: [Change; 4] = [
        (
            |setup| setup.seed = 54321,
            "their seed is 12345 where this plan's is 54321.",
        ),
        (
            |setup| setup.parameters[0].sigma = 5.0,
            "their statistical parameters differ from this plan's.",
        ),
        (
            |setup| setup.method = SamplingMethod::LatinHypercube,
            "their sampling is Random where this plan's is Latin hypercube.",
        ),
        (
            |setup| {
                setup.seed = 7;
                setup.variation = Variation::Mismatch;
            },
            "their seed is 12345 where this plan's is 7 and their variation is Both where \
             this plan's is Mismatch.",
        ),
    ];
    for (change, differs) in changes {
        let mut importing = kept_through(4);
        change(&mut importing.model.sim_setup.run_set.monte_carlo);
        assert_eq!(
            crate::simulation::kept_trials::import(
                &mut importing.model,
                "other.rspice-trials",
                &file
            ),
            Err(format!("{refused}{differs}"))
        );
        assert!(importing.model.simulation.retained.runs.is_empty());
    }
}

/// A project saved mid-campaign keeps its runs' campaigns: the runs read
/// back from their project records resume where the saved run stopped.
#[test]
fn monte_carlo_resumes_a_campaign_a_reopened_project_kept() {
    let mut state = kept_campaign_on(1);
    let setup = &mut state.model.sim_setup.run_set.monte_carlo;
    setup.trials = 6;
    setup.stop_when_known = false;
    run(&mut state);
    let saved = &mut state.model.simulation.retained.runs[0];
    let record = rspice_formats::project_results::ProjectSimulationRun::from(&*saved);
    let text = serde_json::to_string(&record).expect("the run's record writes");
    let read = serde_json::from_str(&text).expect("and reads back");
    *saved = crate::io::restore_project_run(read).expect("the run restores");

    state.model.sim_setup.run_set.monte_carlo.trials = 10;
    run(&mut state);
    let resumed = &state.model.simulation.retained.runs[0];
    assert_eq!(solved(resumed), vec![7, 8, 9, 10], "{:#?}", log_of(resumed));
    assert_saves(&state);
}

/// A run that waits behind another is the run its press prepared, and leaves
/// the one that is going its own yield: both stop once their yield is known,
/// though the setup on the page changed before the second one started.
#[test]
fn a_waiting_monte_carlo_run_is_judged_by_the_setup_it_was_prepared_from() {
    let mut state = kept_campaign_on(1);
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    let mut controller = SimulationController::new();
    press(&mut controller, &mut state);
    press(&mut controller, &mut state);
    assert_eq!(state.model.simulation.execution.queued_runs.len(), 1);
    let setup = &mut state.model.sim_setup.run_set.monte_carlo;
    setup.stop_when_known = false;
    setup.seed = 54321;
    let export_io = MockExportWorkflowIo::default();
    let deadline = Instant::now() + Duration::from_secs(600);
    while controller.has_active_batch() || !state.model.simulation.execution.queued_runs.is_empty()
    {
        assert!(Instant::now() < deadline, "the runs did not end");
        std::thread::sleep(Duration::from_millis(1));
        controller.update(&mut state, &export_io);
    }

    let [second, first] = &state.model.simulation.retained.runs[..] else {
        panic!("two runs");
    };
    assert_eq!(solved(first), (1..=51).collect::<Vec<_>>());
    // The second run is of the first one's campaign, not of the one the page
    // shows now, so it adopts the trials and its yield is known from them.
    assert_eq!(solved(second), Vec::<u64>::new(), "{:#?}", log_of(second));
    for run in [first, second] {
        let lines = log_of(run);
        assert_eq!(
            run.lifecycle,
            SimulationRunLifecycle::Completed,
            "{lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("Monte Carlo stopped after 51 of 100 trials")),
            "{lines:#?}"
        );
        let campaign = run
            .facts
            .as_ref()
            .and_then(|facts| facts.monte_carlo.as_ref());
        assert_eq!(campaign.map(|campaign| campaign.seed), Some(12345));
    }
}

/// The temperature a note on the sheet states is that of every point: of a
/// Monte Carlo run's nominal point, and of each value of a design variable's
/// row. R1 is 1.58 kohm at 85 °C, over RB at 1 kohm.
#[test]
fn every_point_runs_at_the_temperature_the_drawing_states() {
    use crate::state::{DesignNote, DesignNoteKind, Point};
    use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};

    let warm = || {
        let mut state = divider_trials();
        let document = state.model.schematic.document_mut_for_test();
        for component in &mut document.components {
            if component.name == "R1" {
                "tc1=0.01".clone_into(&mut component.params);
            }
        }
        document.design_notes.push(
            DesignNote::new(
                9_001,
                Point::new(100, 400),
                DesignNoteKind::SpiceDirective,
                ".temp 85",
            )
            .expect("a directive the netlist takes"),
        );
        state.model.sim_setup.run_set.monte_carlo.trials = 1;
        state
    };
    let mut trials = warm();
    let mut swept = warm();
    let run_set = &mut swept.model.sim_setup.run_set;
    run_set.mode = RunMode::default();
    let mut row = RunSetDimension::new("row-rb", RunSetDimensionKind::Parameter, &["1k", "2k"]);
    row.target = AxisTarget::Variable {
        name: Some("RB".to_owned()),
    };
    run_set.dimensions = vec![row];
    for (state, expected) in [
        (&mut trials, &[1.0 / 2.58][..]),
        (&mut swept, &[1.0 / 2.58, 2.0 / 3.58][..]),
    ] {
        run(state);
        let runs = &state.model.simulation.retained.runs;
        assert_eq!(runs.len(), 1, "{}", state.model.simulation.execution.status);
        let kept = members(&runs[0]);
        assert!(kept.len() >= expected.len(), "{kept:?}");
        for ((_, _, value), expected) in kept.iter().zip(expected) {
            assert!((value - expected).abs() < 1e-6, "{kept:?}");
        }
        for analysis in &runs[0].analyses {
            let point = analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .expect("a point");
            assert_eq!(point.temperature_celsius(), 85.0);
        }
    }
}
