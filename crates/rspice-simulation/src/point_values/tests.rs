use super::*;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::run_set::{AxisTarget, resolve};

fn variables(own: &[(&str, &str)]) -> EffectiveDesignVariables {
    let own = own
        .iter()
        .map(|(name, expression)| {
            DesignVariable::new(
                *name,
                *expression,
                DesignVariableQuantity::Dimensionless,
                "",
                None,
                false,
            )
            .expect("a well-formed variable")
        })
        .collect::<Vec<_>>();
    EffectiveDesignVariables::of(&[], &own)
}

/// A fresh plan's one transient, stopping at `stop`.
fn stops_at(stop: &str) -> (SimulationPlan, AnalysisInstanceId) {
    let mut plan = SimulationPlan::new();
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        let AnalysisDraft::Transient(draft) = draft else {
            unreachable!("a fresh plan is one transient")
        };
        draft.stop = stop.to_owned();
    })
    .expect("its settings");
    (plan, transient)
}

fn stop_of(plan: &SimulationPlan, transient: AnalysisInstanceId) -> f64 {
    let held = plan.instance(transient).expect("the transient");
    let AnalysisDraft::Transient(draft) = held.draft() else {
        unreachable!("a fresh plan is one transient")
    };
    draft.stop.parse().expect("a number")
}

fn row(variable: &str, values: &[&str]) -> RunSetDimension {
    let mut row = RunSetDimension::new(
        format!("row-{variable}"),
        RunSetDimensionKind::Parameter,
        values,
    );
    row.name = variable.to_owned();
    row.target = AxisTarget::Variable {
        name: Some(variable.to_owned()),
    };
    row
}

fn sweeps(rows: Vec<RunSetDimension>) -> RunSetState {
    RunSetState {
        dimensions: rows,
        ..RunSetState::default()
    }
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= expected.abs() * 1e-12
}

/// A row moves a field through the variables between them, and each point
/// gives the field its own number.
#[test]
fn each_point_gives_a_field_the_number_its_row_sets() {
    let (plan, transient) = stops_at("{tstop}");
    let variables = variables(&[("tstop", "5*period"), ("period", "2u"), ("w", "1u")]);
    let run_set = sweeps(vec![row("period", &["1u", "4u"]), row("w", &["1u", "2u"])]);
    let values = PointValues::of(&plan, &run_set, &variables, &[], 27.0).expect("a row moves it");
    assert_eq!(values.analyses(&run_set), HashSet::from([transient]));
    assert_eq!(
        values.only_row(&run_set).map(|row| row.name.as_str()),
        Some("period"),
        "nothing reads w"
    );
    let mut stops = resolve(&run_set)
        .expect("four points")
        .iter()
        .map(|point| stop_of(&values.plan_at(&values.given(point)).plan, transient))
        .collect::<Vec<_>>();
    stops.sort_by(f64::total_cmp);
    assert_eq!(stops.len(), 4);
    for (stop, expected) in stops.into_iter().zip([5e-6, 5e-6, 2e-5, 2e-5]) {
        assert!(close(stop, expected), "{stop} for {expected}");
    }
}

/// The rows are looked at only where a field follows one.
#[test]
fn a_run_no_row_of_which_moves_a_field_has_no_values_of_its_points() {
    let variables = variables(&[("tstop", "10u"), ("w", "1u")]);
    let none = |stop: &str, rows: Vec<RunSetDimension>| {
        let (plan, _) = stops_at(stop);
        PointValues::of(&plan, &sweeps(rows), &variables, &[], 27.0).is_none()
    };
    assert!(none("{tstop}", Vec::new()));
    assert!(none("{tstop}", vec![row("w", &["1u", "2u"])]));
    assert!(none("10u", vec![row("tstop", &["1u", "2u"])]));
    let mut off = row("tstop", &["1u", "2u"]);
    off.enabled = false;
    assert!(none("{tstop}", vec![off]));
    assert!(!none("{tstop}", vec![row("tstop", &["1u", "2u"])]));
}

/// A temperature row moves a field that reads the temperature, and a note's
/// parameter may follow any variable.
#[test]
fn a_field_follows_the_temperature_and_the_notes() {
    let none = variables(&[]);
    let (plan, transient) = stops_at("{temp*1u}");
    let temperatures = RunSetDimension::new(
        "temperatures",
        RunSetDimensionKind::Temperature,
        &["25", "125"],
    );
    let run_set = sweeps(vec![temperatures]);
    let values = PointValues::of(&plan, &run_set, &none, &[], 27.0).expect("it moves");
    let hot = &resolve(&run_set).expect("two points")[1];
    assert!(close(
        stop_of(&values.plan_at(&values.given(hot)).plan, transient),
        1.25e-4
    ));

    let (plan, transient) = stops_at("{late}");
    let variables = variables(&[("period", "1u")]);
    let cards = [".param late={3*period}".to_owned()];
    let run_set = sweeps(vec![row("period", &["1u", "2u"])]);
    let values = PointValues::of(&plan, &run_set, &variables, &cards, 27.0).expect("it moves");
    let last = &resolve(&run_set).expect("two points")[1];
    assert!(close(
        stop_of(&values.plan_at(&values.given(last)).plan, transient),
        6e-6
    ));
}

/// What a field bound to a moving one reads is worked out with it: an FFT
/// of the transient whose stop a row sets.
#[test]
fn an_analysis_moves_with_the_one_it_is_bound_to() {
    let (mut plan, transient) = stops_at("{tstop}");
    let (fft, _) = plan.insert(AnalysisKind::Fft).expect("an FFT inserts");
    plan.bind_dependency(fft, AnalysisKind::Transient, transient)
        .expect("it reads the transient");
    let (ac, _) = plan.insert(AnalysisKind::Ac).expect("an AC inserts");
    let variables = variables(&[("tstop", "10u")]);
    let run_set = sweeps(vec![row("tstop", &["10u", "20u"])]);
    let values = PointValues::of(&plan, &run_set, &variables, &[], 27.0).expect("it moves");
    let moved = values.analyses(&run_set);
    assert!(moved.contains(&transient) && moved.contains(&fft));
    assert!(!moved.contains(&ac));
}

/// The ends are the least and the most of each moving row, with every other
/// moving row's, and the test's own values.
#[test]
fn the_ends_of_the_rows_hold_the_most_a_field_takes() {
    let (plan, transient) = stops_at("{n*period}");
    let variables = variables(&[("n", "1"), ("period", "1u")]);
    let run_set = sweeps(vec![
        row("n", &["5", "2", "9"]),
        row("period", &["3u", "1u", "2u"]),
    ]);
    let values = PointValues::of(&plan, &run_set, &variables, &[], 27.0).expect("it moves");
    let stops = values
        .ends(&run_set)
        .iter()
        .map(|given| stop_of(&values.plan_at(given).plan, transient))
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 5, "{stops:?}");
    assert!(close(stops.iter().copied().fold(0.0, f64::max), 2.7e-5));
    assert!(close(*stops.last().expect("the test's own"), 1e-6));
}

/// The ends of many rows are a few points, not every crossing of them, and
/// the one with the most of each is among them. An analysis that reads one
/// row adds the ends of that row alone.
#[test]
fn the_ends_of_twelve_rows_are_a_few_points() {
    let names = (1..=12).map(|at| format!("t{at}")).collect::<Vec<_>>();
    let own = names
        .iter()
        .map(|name| (name.as_str(), "1u"))
        .chain([("points", "10")])
        .collect::<Vec<_>>();
    let (mut plan, transient) = stops_at(&format!("{{{}}}", names.join("+")));
    let (ac, _) = plan.insert(AnalysisKind::Ac).expect("an AC inserts");
    plan.edit(ac, |draft| {
        let AnalysisDraft::Ac(draft) = draft else {
            unreachable!("an AC's draft is an AC's")
        };
        draft.points = "{points}".to_owned();
    })
    .expect("its settings");
    let variables = variables(&own);
    let run_set = sweeps(
        names
            .iter()
            .map(|name| row(name, &["3u", "2u", "4u"]))
            .chain([row("points", &["20", "30"])])
            .collect(),
    );
    let values = PointValues::of(&plan, &run_set, &variables, &[], 27.0).expect("they move");
    let ends = values.ends(&run_set);
    // Twelve rows alone and together, at both ends; the AC's row at both;
    // the test's own values.
    assert_eq!(ends.len(), 2 * (12 + 1) + 2 + 1);
    let longest = ends
        .iter()
        .map(|given| stop_of(&values.plan_at(given).plan, transient))
        .fold(0.0, f64::max);
    assert!(close(longest, 4.8e-5), "{longest}");
}
