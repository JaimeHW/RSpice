//! An analysis's field that names a variable of its test: the run solves with
//! the variable's number, each point of a sweep with its own, and what reads
//! the settings before the run reads the same numbers.

use super::*;
use crate::simulation::controller::test_execution::{pvt, run_generated_batch};
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::multi_run::AnalysisSpec;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};

/// The divider with the analyses `kinds`, set by `edit`, and the variable
/// `tstop` at 10 us.
fn divider_with(kinds: &[AnalysisKind], edit: impl Fn(&mut AnalysisDraft)) -> RunTestHost {
    let mut state = pvt::divider();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    for kind in kinds {
        let (analysis, _) = plan.insert(*kind).expect("it inserts");
        plan.edit(analysis, |draft| edit(draft))
            .expect("its settings");
    }
    add(&mut state, "tstop", "10u");
    state
}

fn add(state: &mut RunTestHost, name: &str, expression: &str) {
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a plan")
        .id();
    let variable = DesignVariable::new(
        name,
        expression,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable");
    state
        .model
        .workspace
        .content
        .add_design_variable(plan, variable)
        .expect("the store takes the variable");
}

/// Sweep the variable `name` over `values`.
fn sweep(state: &mut RunTestHost, name: &str, values: &[&str]) {
    let mut row = RunSetDimension::new("row", RunSetDimensionKind::Parameter, values);
    name.clone_into(&mut row.name);
    row.target = AxisTarget::Variable {
        name: Some(name.to_owned()),
    };
    state.model.sim_setup.run_set.dimensions = vec![row];
}

fn prepared(
    state: &mut RunTestHost,
) -> Result<PreparedRunSnapshot, crate::simulation::execution::PreparationError> {
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    SimulationController::build_prepared_snapshot(&*state, SimulationRunIntent::SimulateRunSet)
}

/// The stop time of each transient the run dispatches, with the one its
/// deck's own card states.
fn dispatched_stops(state: &mut RunTestHost) -> Vec<(f64, f64)> {
    let snapshot = prepared(state).expect("the test prepares");
    let mut controller = SimulationController::new();
    controller
        .retain_prepared_from(&*state, snapshot)
        .expect("the snapshot is current");
    let dispatch = controller
        .consume_snapshot_for_dispatch(&*state)
        .expect("the run dispatches");
    let mut stops = dispatch
        .tasks()
        .filter_map(|task| {
            let AnalysisSpec::Transient { stop_time, .. } = task.spec() else {
                return None;
            };
            let deck = task.executable_netlist().to_string();
            let cards = deck
                .lines()
                .filter(|line| line.to_ascii_lowercase().starts_with(".tran "))
                .collect::<Vec<_>>();
            let [card] = cards.as_slice() else {
                panic!("one transient, one card: {cards:?}");
            };
            let stated = card.split_whitespace().nth(2).expect("a stop time");
            Some((
                *stop_time,
                crate::quantity::parse_engineering_value(stated).expect("a number"),
            ))
        })
        .collect::<Vec<_>>();
    stops.sort_by(|left, right| left.0.total_cmp(&right.0));
    stops
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= expected.abs() * 1e-9
}

fn transient_to(stop: &'static str, step: &'static str) -> impl Fn(&mut AnalysisDraft) {
    move |draft| {
        let AnalysisDraft::Transient(draft) = draft else {
            unreachable!("only a transient is added")
        };
        stop.clone_into(&mut draft.stop);
        step.clone_into(&mut draft.step);
    }
}

/// A transient to `{tstop}` runs to the variable's 10 us; under a row that
/// sets the variable, each point runs to its own, in the request, in the
/// deck's card and in the waveform it gives.
#[test]
fn a_transient_runs_to_the_time_its_variable_has_at_each_point() {
    let mut state = divider_with(
        &[AnalysisKind::Transient],
        transient_to("{tstop}", "{tstop/100}"),
    );
    let stops = dispatched_stops(&mut state);
    let [(stop, stated)] = stops.as_slice() else {
        panic!("one point: {stops:?}");
    };
    assert!(close(*stop, 1e-5) && close(*stated, 1e-5), "{stops:?}");

    sweep(&mut state, "tstop", &["5u", "20u"]);
    let stops = dispatched_stops(&mut state);
    assert_eq!(stops.len(), 2, "{stops:?}");
    for ((stop, stated), expected) in stops.into_iter().zip([5e-6, 2e-5]) {
        assert!(close(stop, expected) && close(stated, expected), "{stop}");
    }

    let run = run_generated_batch(state, SimulationRunLifecycle::Completed);
    let mut ends = run
        .analyses
        .iter()
        .filter_map(|analysis| {
            let wave = analysis
                .waveforms
                .iter()
                .find(|wave| wave.name.eq_ignore_ascii_case("V(out)"))?;
            wave.x.sample(wave.x.len().checked_sub(1)?)
        })
        .collect::<Vec<_>>();
    ends.sort_by(f64::total_cmp);
    assert_eq!(ends.len(), 2, "{ends:?}");
    assert!(close(ends[0], 5e-6) && close(ends[1], 2e-5), "{ends:?}");
}

/// The card of an FFT follows its variable with the transient it reads.
#[test]
fn a_bound_ffts_window_follows_the_variable_of_its_transient() {
    let mut state = divider_with(&[AnalysisKind::Transient], transient_to("{tstop}", "10n"));
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    let transient = plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == AnalysisKind::Transient && instance.enabled())
        .expect("the transient")
        .id();
    let (fft, _) = plan.insert(AnalysisKind::Fft).expect("an FFT inserts");
    plan.edit(fft, |draft| {
        let AnalysisDraft::Fft(draft) = draft else {
            unreachable!("an FFT's draft is an FFT's")
        };
        "V(out)".clone_into(&mut draft.output);
        draft.points = 64;
        "{tstop/2}".clone_into(&mut draft.start);
    })
    .expect("its settings");
    plan.bind_dependency(fft, AnalysisKind::Transient, transient)
        .expect("it reads the transient");
    sweep(&mut state, "tstop", &["10u", "40u"]);

    let snapshot = prepared(&mut state).expect("the test prepares");
    let mut controller = SimulationController::new();
    controller
        .retain_prepared_from(&state, snapshot)
        .expect("the snapshot is current");
    let dispatch = controller
        .consume_snapshot_for_dispatch(&state)
        .expect("the run dispatches");
    let mut starts = dispatch
        .tasks()
        .filter(|task| matches!(task.spec(), AnalysisSpec::Transient { .. }))
        .map(|task| {
            let deck = task.executable_netlist().to_string();
            let card = deck
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with(".fft "))
                .expect("its FFT's card")
                .to_ascii_lowercase();
            let start = card
                .split_once("start=")
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .expect("a start");
            crate::quantity::parse_engineering_value(start).expect("a number")
        })
        .collect::<Vec<_>>();
    starts.sort_by(f64::total_cmp);
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(
        close(starts[0], 5e-6) && close(starts[1], 2e-5),
        "{starts:?}"
    );
}

/// A name the test gives no value stops the run by the analysis, its field
/// and the name; a value of a row that leaves it nothing to run stops it by
/// the row.
#[test]
fn a_field_without_a_number_stops_the_run_naming_what_to_change() {
    let mut state = divider_with(&[AnalysisKind::Transient], transient_to("{tend}", "10n"));
    let refused = prepared(&mut state)
        .expect_err("nothing defines tend")
        .to_string();
    assert!(
        refused.contains("Stop time: tend is not defined in the active test."),
        "{refused}"
    );

    let mut state = divider_with(&[AnalysisKind::Transient], transient_to("{tstop}", "10n"));
    sweep(&mut state, "tstop", &["10u", "0"]);
    let refused = prepared(&mut state).expect_err("a stop time of zero");
    assert!(
        refused
            .message()
            .starts_with("The row tstop cannot run 0: "),
        "{refused}"
    );
}

/// The size of a run is read at the most its rows make of each analysis, as
/// a field without a variable gives it.
#[test]
fn the_size_of_a_run_is_read_at_the_most_its_points_hold() {
    let points = |points: &str, rows: bool| {
        let points = points.to_owned();
        let mut state = divider_with(&[AnalysisKind::Ac], move |draft| {
            let AnalysisDraft::Ac(draft) = draft else {
                unreachable!("only an AC is added")
            };
            draft.sweep = 2;
            points.clone_into(&mut draft.points);
        });
        add(&mut state, "n", "10");
        if rows {
            sweep(&mut state, "n", &["40", "20"]);
        }
        SimulationController::new()
            .save_points(&state.model)
            .expect("the test prepares")
            .0
    };
    assert_eq!(points("{n}", false), points("10", false));
    assert_eq!(points("{n}", true), points("40", true));
}

/// Each reader of the settings before a run takes the numbers the run takes:
/// the card a row copies and the check before Run.
#[test]
fn the_card_and_the_check_read_the_variables_number() {
    let mut state = divider_with(&[AnalysisKind::Transient], transient_to("{2*tstop}", "10n"));
    state.sync_active_schematic_to_workspace();
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a plan");
    let draft = plan
        .instances()
        .iter()
        .find(|instance| instance.enabled())
        .expect("the transient")
        .draft()
        .clone();
    let card = SimulationController::new()
        .analysis_draft_directive(&state.model, &draft)
        .expect("it writes a card");
    let stated = card.split_whitespace().nth(2).expect("a stop time");
    assert!(close(
        crate::quantity::parse_engineering_value(stated).expect("a number"),
        2e-5
    ));

    let settings = state.model.settings_in_force();
    let held = settings.stable_analysis_plan().expect("a plan");
    assert!(
        held.instances()
            .iter()
            .filter(|instance| instance.enabled())
            .all(|instance| settings.refusals(instance.id()).is_empty())
    );
}
